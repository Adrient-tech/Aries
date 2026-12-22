//! Hardware-decoded video to a GPU layer, without a CPU copy.
//!
//! The decoder (VA-API through `aries-video`) hands over each picture as
//! dmabuf planes (`VideoSurface`). This file imports the planes into EGL,
//! converts YUV to RGB in a small fragment shader (matrix and range of the
//! stream), and renders the result into one of three linear dmabuf buffers
//! that the window samples directly (the same ring the WebGL path uses).
//!
//! Why the conversion runs in GL and not in the window's wgpu: decoder
//! surfaces are tiled or compressed (Intel Y-tiled, AMD DCC). Importing such a
//! buffer into Vulkan needs `VK_EXT_image_drm_format_modifier`, which wgpu 29
//! does not enable. EGL imports tiled dmabufs with their modifier, so GL reads
//! the decoder's memory as it is and writes a linear RGBA picture the window
//! can use.
//!
//! Pacing: the page decides which decoded picture is current from the media
//! clock and calls `set_surface` when it changes. `present` converts only a
//! picture it has not converted yet, at the page's frame boundary.

use std::{
    cell::RefCell,
    ffi::c_void,
    os::fd::AsRawFd,
    rc::Rc,
    sync::Arc,
};

use aries_gpu_layer::{
    ColorMatrix, DmabufImage, DynamicRangeLimit, ToneMap, LayerFrame, LayerImage, LayerPresent, LayerSlot, SharedGpu,
    VideoSurface,
};

use crate::{
    egl::{DmabufApi, EglContext},
    gl::{self, Gl},
};

const TEXTURE_2D: u32 = 0x0DE1;
const TEXTURE0: u32 = 0x84C0;
const TEXTURE1: u32 = 0x84C1;
const TEXTURE_MIN_FILTER: u32 = 0x2801;
const TEXTURE_MAG_FILTER: u32 = 0x2800;
const TEXTURE_WRAP_S: u32 = 0x2802;
const TEXTURE_WRAP_T: u32 = 0x2803;
const LINEAR: i32 = 0x2601;
const CLAMP_TO_EDGE: i32 = 0x812F;
const VERTEX_SHADER: u32 = 0x8B31;
const FRAGMENT_SHADER: u32 = 0x8B30;
const COMPILE_STATUS: u32 = 0x8B81;
const LINK_STATUS: u32 = 0x8B82;
const TRIANGLES: u32 = 0x0004;
const RING_LEN: usize = 3;
/// Id of the video context in `EglContext` bookkeeping (WebGL contexts count
/// up from 1).
const VIDEO_CONTEXT_ID: u64 = u64::MAX - 1;

const VERTEX: &str = "#version 300 es
out vec2 uv;
void main() {
    // One triangle covering the target. uv (0,0) is the top-left of the
    // picture, which is row 0 of the linear output buffer.
    vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    uv = corner;
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
";

/// Start of the fragment shader (before the shared HDR functions).
const FRAGMENT_HEAD: &str = "#version 300 es
precision highp float;
uniform sampler2D y_tex;
uniform sampler2D uv_tex;
// x: offset, y: scale (code values to 0..1 range), z: sample scale
uniform vec3 y_params;
uniform vec3 c_params;
// R from Cr, G from Cb, G from Cr, B from Cb
uniform vec4 k;
// HDR: mode 0 = none, 1 = SDR in BT.2020 primaries, 2 = PQ, 3 = HLG.
// hdr_range: x = stream peak, y = output headroom (multiples of SDR white).
uniform int hdr_mode;
uniform vec3 hdr_range;
in vec2 uv;
out vec4 color;
";

/// The rest of the fragment shader (after the shared HDR functions).
const FRAGMENT_MAIN: &str = "void main() {
    float y = (texture(y_tex, uv).r * y_params.z - y_params.x) * y_params.y;
    vec2 c = (texture(uv_tex, uv).rg * c_params.z - vec2(c_params.x)) * c_params.y;
    float r = y + k.x * c.y;
    float g = y - k.y * c.x - k.z * c.y;
    float b = y + k.w * c.x;
    vec3 rgb = clamp(vec3(r, g, b), 0.0, 1.0);
    if (hdr_mode != 0) {
        rgb = aries_hdr_to_srgb(rgb, hdr_mode, hdr_range.x, hdr_range.y);
    }
    color = vec4(rgb, 1.0);
}
";

/// Fragment shader: YCbCr to R'G'B', then the tone map for HDR streams
/// (functions shared with the CPU path, see `aries_gpu_layer::hdr`).
fn fragment_source() -> String {
    format!("{FRAGMENT_HEAD}{}{FRAGMENT_MAIN}", aries_gpu_layer::hdr::TONE_MAP_GLSL)
}

/// The shared GL context and program for all video layers of this thread.
struct VideoGl {
    egl: EglContext,
    gl: Gl,
    api: DmabufApi,
    program: u32,
    locations: Locations,
}

struct Locations {
    y_tex: i32,
    uv_tex: i32,
    y_params: i32,
    c_params: i32,
    k: i32,
    hdr_mode: i32,
    hdr_range: i32,
}

thread_local! {
    static VIDEO_GL: RefCell<Option<Result<Rc<VideoGl>, String>>> = const { RefCell::new(None) };
}

fn video_gl() -> Result<Rc<VideoGl>, String> {
    VIDEO_GL.with(|slot| {
        slot.borrow_mut()
            .get_or_insert_with(|| VideoGl::new().map(Rc::new))
            .clone()
    })
}

impl VideoGl {
    fn new() -> Result<Self, String> {
        let egl = EglContext::new(VIDEO_CONTEXT_ID)?;
        if !egl.make_current() {
            return Err("eglMakeCurrent failed for the video context".to_owned());
        }
        let gl = Gl::load(&|name| egl.proc_address(name))?;
        let api = egl.dmabuf_api().ok_or_else(|| "EGL has no dmabuf import".to_owned())?;
        // SAFETY: the context was just made current on this thread.
        let extensions = unsafe { gl::get_string(&gl, gl::EXTENSIONS) };
        if !extensions.split(' ').any(|name| name == "GL_OES_EGL_image") {
            return Err("GL_OES_EGL_image is missing".to_owned());
        }
        // 16-bit planes (P010) sample as normalized values only with this.
        let has_norm16 = extensions.split(' ').any(|name| name == "GL_EXT_texture_norm16");
        if !has_norm16 {
            eprintln!("aries-webgl: no GL_EXT_texture_norm16, 10-bit video falls back to read-back");
        }
        let program = compile_program(&gl)?;
        let location = |name: &str| {
            let name = std::ffi::CString::new(name).expect("static name");
            // SAFETY: context is current; `name` is NUL terminated.
            unsafe { (gl.GetUniformLocation)(program, name.as_ptr()) }
        };
        let locations = Locations {
            y_tex: location("y_tex"),
            uv_tex: location("uv_tex"),
            y_params: location("y_params"),
            c_params: location("c_params"),
            k: location("k"),
            hdr_mode: location("hdr_mode"),
            hdr_range: location("hdr_range"),
        };
        Ok(Self { egl, gl, api, program, locations })
    }
}

fn compile_program(gl: &Gl) -> Result<u32, String> {
    let compile = |kind: u32, source: &str| -> Result<u32, String> {
        let text = std::ffi::CString::new(source).expect("shader text");
        // SAFETY: context is current; pointers are live for the calls.
        unsafe {
            let shader = (gl.CreateShader)(kind);
            let pointer = text.as_ptr();
            (gl.ShaderSource)(shader, 1, &pointer, std::ptr::null());
            (gl.CompileShader)(shader);
            let mut status = 0;
            (gl.GetShaderiv)(shader, COMPILE_STATUS, &mut status);
            if status == 0 {
                let mut log = vec![0u8; 512];
                let mut length = 0;
                (gl.GetShaderInfoLog)(shader, 512, &mut length, log.as_mut_ptr().cast());
                (gl.DeleteShader)(shader);
                log.truncate(length.max(0) as usize);
                return Err(format!("video shader: {}", String::from_utf8_lossy(&log)));
            }
            Ok(shader)
        }
    };
    let vertex = compile(VERTEX_SHADER, VERTEX)?;
    let fragment = compile(FRAGMENT_SHADER, &fragment_source())?;
    // SAFETY: context is current.
    unsafe {
        let program = (gl.CreateProgram)();
        (gl.AttachShader)(program, vertex);
        (gl.AttachShader)(program, fragment);
        (gl.LinkProgram)(program);
        (gl.DeleteShader)(vertex);
        (gl.DeleteShader)(fragment);
        let mut status = 0;
        (gl.GetProgramiv)(program, LINK_STATUS, &mut status);
        if status == 0 {
            (gl.DeleteProgram)(program);
            return Err("video shader link failed".to_owned());
        }
        Ok(program)
    }
}

/// Offsets, scales and matrix terms for one stream.
struct Conversion {
    y_params: [f32; 3],
    c_params: [f32; 3],
    k: [f32; 4],
}

fn conversion(surface: &VideoSurface) -> Conversion {
    let (kr, kb) = match surface.matrix {
        ColorMatrix::Bt601 => (0.299f32, 0.114f32),
        ColorMatrix::Bt709 => (0.2126, 0.0722),
        ColorMatrix::Bt2020 => (0.2627, 0.0593),
    };
    let kg = 1.0 - kr - kb;
    let k = [
        2.0 * (1.0 - kr),
        2.0 * kb * (1.0 - kb) / kg,
        2.0 * kr * (1.0 - kr) / kg,
        2.0 * (1.0 - kb),
    ];
    let bits = u32::from(surface.bit_depth.clamp(8, 16));
    let shift = bits - 8;
    let max = ((1u32 << bits) - 1) as f32;
    let code = |value: u32| (value << shift) as f32;
    let (y_offset, y_scale, c_scale) = if surface.full_range {
        (0.0, 1.0, 1.0)
    } else {
        (code(16) / max, max / code(219), max / code(224))
    };
    let c_offset = code(128) / max;
    // 10-bit P010 stores the code in the high bits of a 16-bit word, so the
    // normalized sample is code * 64 / 65535 and needs this correction.
    let padding = 16 - bits.min(16);
    let sample_scale = if bits > 8 && bits < 16 {
        65535.0 / (65535.0 - ((1u32 << padding) - 1) as f32)
    } else {
        1.0
    };
    Conversion {
        y_params: [y_offset, y_scale, sample_scale],
        c_params: [c_offset, c_scale, sample_scale],
        k,
    }
}

/// The tone map for a picture, or `None` when it is plain SDR (or tone
/// mapping is turned off with `ARIES_HDR_TONEMAP=0`).
fn hdr_tone_map(surface: &VideoSurface, limit: DynamicRangeLimit) -> Option<ToneMap> {
    if !surface.hdr.needs_conversion() {
        return None;
    }
    let map = ToneMap::new(&surface.hdr, aries_gpu_layer::hdr::effective_headroom(limit));
    (map.shader_mode() != 0).then_some(map)
}

struct Target {
    image: Arc<DmabufImage>,
    egl_image: *mut c_void,
    texture: u32,
    fbo: u32,
}

struct Ring {
    targets: Vec<Target>,
    next: usize,
    width: u32,
    height: u32,
}

/// One video element shown through a GPU layer.
pub struct VideoLayer {
    gl: Rc<VideoGl>,
    ring: RefCell<Option<Ring>>,
    latest: RefCell<Option<Arc<VideoSurface>>>,
    converted: RefCell<Option<Arc<VideoSurface>>>,
    off: std::cell::Cell<bool>,
    /// The GPU match and format checks passed once for this layer.
    device_checked: std::cell::Cell<bool>,
    /// CSS `dynamic-range-limit` of the element.
    range_limit: std::cell::Cell<DynamicRangeLimit>,
    /// Limit the newest picture was converted with; a change re-converts it.
    converted_limit: std::cell::Cell<DynamicRangeLimit>,
}

impl VideoLayer {
    /// `Err` when this machine cannot import dmabufs into EGL; the caller then
    /// keeps the read-back path.
    pub fn new() -> Result<Rc<Self>, String> {
        Ok(Rc::new(Self {
            gl: video_gl()?,
            ring: RefCell::new(None),
            latest: RefCell::new(None),
            converted: RefCell::new(None),
            off: std::cell::Cell::new(false),
            device_checked: std::cell::Cell::new(false),
            range_limit: std::cell::Cell::new(DynamicRangeLimit::default()),
            converted_limit: std::cell::Cell::new(DynamicRangeLimit::default()),
        }))
    }

    /// The element's computed `dynamic-range-limit` changed.
    pub fn set_dynamic_range_limit(&self, limit: DynamicRangeLimit) {
        self.range_limit.set(limit);
    }

    /// The page chose a new current picture (from the media clock).
    pub fn set_surface(&self, surface: Option<Arc<VideoSurface>>) {
        *self.latest.borrow_mut() = surface;
    }

    /// Convert the current picture into the layer, if it is new.
    pub fn present(&self, slot: &LayerSlot) -> LayerPresent {
        if self.off.get() {
            return LayerPresent::Unavailable;
        }
        let Some(surface) = self.latest.borrow().clone() else {
            return LayerPresent::Unchanged;
        };
        if self
            .converted
            .borrow()
            .as_ref()
            .is_some_and(|done| Arc::ptr_eq(done, &surface))
            && self.converted_limit.get() == self.range_limit.get()
        {
            return LayerPresent::Unchanged;
        }
        let Some(gpu) = aries_gpu_layer::shared_gpu() else {
            return LayerPresent::Unavailable;
        };
        match self.convert(&surface, &gpu, slot) {
            Ok(result) => {
                if result == LayerPresent::New {
                    self.converted_limit.set(self.range_limit.get());
                    *self.converted.borrow_mut() = Some(surface);
                }
                result
            }
            Err(error) => {
                eprintln!("aries-webgl: video layer unavailable, using read-back: {error}");
                self.off.set(true);
                LayerPresent::Unavailable
            }
        }
    }

    fn convert(
        &self,
        surface: &VideoSurface,
        gpu: &SharedGpu,
        slot: &LayerSlot,
    ) -> Result<LayerPresent, String> {
        let video = &*self.gl;
        if surface.planes.len() != 2 {
            return Err("video surface is not two-plane YUV".to_owned());
        }
        if !video.egl.make_current() {
            return Err("eglMakeCurrent failed".to_owned());
        }
        if !self.device_checked.get() {
            // The GL driver must be the window's GPU, and the display must
            // import the decoder's plane formats with the surface's modifier.
            crate::context::verify_same_gpu(&video.gl, &video.egl, &gpu.device)?;
            let (luma, chroma) = if surface.bit_depth > 8 {
                (aries_gpu_layer_format::R16, aries_gpu_layer_format::GR1616)
            } else {
                (aries_gpu_layer_format::R8, aries_gpu_layer_format::GR88)
            };
            if !video.api.supports_modifier(luma, surface.modifier)
                || !video.api.supports_modifier(chroma, surface.modifier)
            {
                return Err("EGL cannot import this decoder buffer format".to_owned());
            }
            self.device_checked.set(true);
        }
        self.ensure_ring(surface, gpu)?;
        let mut ring = self.ring.borrow_mut();
        let Some(ring) = ring.as_mut() else {
            return Err("video ring buffers are missing".to_owned());
        };
        let Some(index) = (0..ring.targets.len())
            .map(|step| (ring.next + step) % ring.targets.len())
            .find(|index| Arc::strong_count(&ring.targets[*index].image) == 1)
        else {
            return Ok(LayerPresent::Busy);
        };

        let (luma_format, chroma_format) = if surface.bit_depth > 8 {
            (aries_gpu_layer_format::R16, aries_gpu_layer_format::GR1616)
        } else {
            (aries_gpu_layer_format::R8, aries_gpu_layer_format::GR88)
        };
        let (width, height) = (surface.width, surface.height);
        let luma = &surface.planes[0];
        let chroma = &surface.planes[1];
        let luma_image = video.api.import(
            luma.fd.as_raw_fd(),
            width,
            height,
            luma.pitch,
            luma.offset,
            luma_format,
            surface.modifier,
        )?;
        let chroma_image = match video.api.import(
            chroma.fd.as_raw_fd(),
            width.div_ceil(2),
            height.div_ceil(2),
            chroma.pitch,
            chroma.offset,
            chroma_format,
            surface.modifier,
        ) {
            Ok(image) => image,
            Err(error) => {
                video.api.destroy(luma_image);
                return Err(error);
            }
        };

        let conversion = conversion(surface);
        let tone = hdr_tone_map(surface, self.range_limit.get());
        let target = &ring.targets[index];
        let gl = &video.gl;
        let mut textures = [0u32; 2];
        // SAFETY: the video context is current; every pointer is a live local.
        unsafe {
            (gl.GenTextures)(2, textures.as_mut_ptr());
            for (unit, (texture, image)) in
                [(TEXTURE0, (textures[0], luma_image)), (TEXTURE1, (textures[1], chroma_image))]
            {
                (gl.ActiveTexture)(unit);
                (gl.BindTexture)(TEXTURE_2D, texture);
                video.api.bind_to_texture(image);
                (gl.TexParameteri)(TEXTURE_2D, TEXTURE_MIN_FILTER, LINEAR);
                (gl.TexParameteri)(TEXTURE_2D, TEXTURE_MAG_FILTER, LINEAR);
                (gl.TexParameteri)(TEXTURE_2D, TEXTURE_WRAP_S, CLAMP_TO_EDGE);
                (gl.TexParameteri)(TEXTURE_2D, TEXTURE_WRAP_T, CLAMP_TO_EDGE);
            }
            (gl.BindFramebuffer)(gl::FRAMEBUFFER, target.fbo);
            (gl.Viewport)(0, 0, width as i32, height as i32);
            (gl.Disable)(gl::SCISSOR_TEST);
            (gl.UseProgram)(video.program);
            (gl.Uniform1i)(video.locations.y_tex, 0);
            (gl.Uniform1i)(video.locations.uv_tex, 1);
            (gl.Uniform3f)(
                video.locations.y_params,
                conversion.y_params[0],
                conversion.y_params[1],
                conversion.y_params[2],
            );
            (gl.Uniform3f)(
                video.locations.c_params,
                conversion.c_params[0],
                conversion.c_params[1],
                conversion.c_params[2],
            );
            (gl.Uniform4f)(
                video.locations.k,
                conversion.k[0],
                conversion.k[1],
                conversion.k[2],
                conversion.k[3],
            );
            (gl.Uniform1i)(video.locations.hdr_mode, tone.map_or(0, |map| map.shader_mode()));
            let (peak, headroom) = tone.map_or((1.0, 1.0), |map| (map.peak, map.headroom));
            (gl.Uniform3f)(video.locations.hdr_range, peak, headroom, 0.0);
            (gl.DrawArrays)(TRIANGLES, 0, 3);
        }
        // SAFETY: context is current.
        let fence = video.api.fence_fd(|| unsafe { (gl.Flush)() });
        if fence.is_none() {
            // No native fence: wait on the GPU. Still no pixel copy.
            // SAFETY: context is current.
            unsafe { (gl.Finish)() };
        }
        // SAFETY: the textures and images were made above on this context.
        unsafe {
            (gl.BindFramebuffer)(gl::FRAMEBUFFER, 0);
            (gl.DeleteTextures)(2, textures.as_ptr());
        }
        video.api.destroy(luma_image);
        video.api.destroy(chroma_image);

        let image = target.image.clone();
        ring.next = (index + 1) % ring.targets.len();
        slot.publish(LayerFrame {
            image: LayerImage::Dmabuf(image),
            width,
            height,
            fence,
            // The decoder surface may be recycled only after the GPU read it.
            keep_alive: Some(surface.keep_alive.clone()),
            serial: 0,
        });
        Ok(LayerPresent::New)
    }

    fn ensure_ring(&self, surface: &VideoSurface, gpu: &SharedGpu) -> Result<(), String> {
        let mut ring = self.ring.borrow_mut();
        if let Some(existing) = ring.as_ref()
            && existing.width == surface.width
            && existing.height == surface.height
        {
            return Ok(());
        }
        if let Some(old) = ring.take() {
            self.free_targets(old.targets);
        }
        let mut targets = Vec::with_capacity(RING_LEN);
        for _ in 0..RING_LEN {
            match self.new_target(surface.width, surface.height, gpu) {
                Ok(target) => targets.push(target),
                Err(error) => {
                    self.free_targets(targets);
                    return Err(error);
                }
            }
        }
        *ring = Some(Ring { targets, next: 0, width: surface.width, height: surface.height });
        Ok(())
    }

    fn new_target(&self, width: u32, height: u32, gpu: &SharedGpu) -> Result<Target, String> {
        let video = &*self.gl;
        let image = DmabufImage::allocate(&gpu.device, width, height)?;
        let egl_image = video.api.import(
            image.fd.as_raw_fd(),
            image.width,
            image.height,
            image.stride,
            image.offset,
            image.fourcc,
            image.modifier,
        )?;
        let gl = &video.gl;
        let (mut texture, mut fbo) = (0, 0);
        // SAFETY: the video context is current; pointers are live locals.
        let complete = unsafe {
            (gl.GenTextures)(1, &mut texture);
            (gl.BindTexture)(TEXTURE_2D, texture);
            video.api.bind_to_texture(egl_image);
            (gl.GenFramebuffers)(1, &mut fbo);
            (gl.BindFramebuffer)(gl::FRAMEBUFFER, fbo);
            (gl.FramebufferTexture2D)(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0, TEXTURE_2D, texture, 0);
            let complete = (gl.CheckFramebufferStatus)(gl::FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE;
            (gl.BindFramebuffer)(gl::FRAMEBUFFER, 0);
            complete
        };
        let target = Target { image: Arc::new(image), egl_image, texture, fbo };
        if complete {
            Ok(target)
        } else {
            self.free_targets(vec![target]);
            Err("the video output buffer is not renderable".to_owned())
        }
    }

    fn free_targets(&self, targets: Vec<Target>) {
        let video = &*self.gl;
        if !video.egl.make_current() {
            return;
        }
        for target in targets {
            // SAFETY: the video context is current.
            unsafe {
                (video.gl.DeleteFramebuffers)(1, &target.fbo);
                (video.gl.DeleteTextures)(1, &target.texture);
            }
            video.api.destroy(target.egl_image);
        }
    }
}

impl Drop for VideoLayer {
    fn drop(&mut self) {
        if let Some(ring) = self.ring.get_mut().take() {
            self.free_targets(ring.targets);
        }
    }
}

/// The DRM fourccs of the single planes (kept here so this file does not
/// depend on how `aries-gpu-layer` spells them).
mod aries_gpu_layer_format {
    pub(super) const R8: u32 = u32::from_le_bytes(*b"R8  ");
    pub(super) const GR88: u32 = u32::from_le_bytes(*b"GR88");
    pub(super) const R16: u32 = u32::from_le_bytes(*b"R16 ");
    pub(super) const GR1616: u32 = u32::from_le_bytes(*b"GR32");
}
