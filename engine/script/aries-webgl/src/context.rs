//! A WebGL context: one GLES 3 context plus the page-visible drawing buffer.
//!
//! The drawing buffer is a framebuffer object (`fbo`), optionally multisampled.
//! When the page has drawn since the last frame, `read_frame` resolves it,
//! reads it back as RGBA and hands the bytes to the canvas.
//!
//! Zero-copy path: `present_to_slot` copies the drawing buffer on the GPU
//! (flipped, resolved) into one of three dmabuf-backed buffers and publishes
//! it, with a sync_file fence, to the canvas's `LayerSlot`. The window samples
//! that buffer directly. `read_frame` remains for on-demand pixels
//! (`toDataURL`, `drawImage(canvas)`) and for machines without dmabuf support.

use std::{
    ffi::c_void,
    os::fd::AsRawFd,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use aries_gpu_layer::{DmabufImage, LayerFrame, LayerImage, LayerPresent, LayerSlot, SharedGpu};

use crate::{
    egl::{DmabufApi, EglContext},
    gl,
};

const TEXTURE_BINDING_2D: u32 = 0x8069;
const TEXTURE_2D: u32 = 0x0DE1;
/// Buffers in the dmabuf ring: one on screen, one waiting, one being drawn.
pub(crate) const RING_LEN: usize = 3;

static NEXT_CONTEXT_ID: AtomicU64 = AtomicU64::new(1);

const RENDERBUFFER_BINDING: u32 = 0x8CA7;
const FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
const PACK_ALIGNMENT: u32 = 0x0D05;
const PIXEL_PACK_BUFFER_BINDING: u32 = 0x88ED;
const PIXEL_PACK_BUFFER: u32 = 0x88EB;
const PACK_ROW_LENGTH: u32 = 0x0D02;
const PACK_SKIP_PIXELS: u32 = 0x0D04;
const PACK_SKIP_ROWS: u32 = 0x0D03;
const DEPTH_COMPONENT24: u32 = 0x81A6;
const COLOR_WRITEMASK: u32 = 0x0C23;
const DEPTH_WRITEMASK: u32 = 0x0B72;
const STENCIL_WRITEMASK: u32 = 0x0B98;
const COLOR_CLEAR_VALUE: u32 = 0x0C22;
const DEPTH_CLEAR_VALUE: u32 = 0x0B73;
const STENCIL_CLEAR_VALUE: u32 = 0x0B91;

/// WebGLContextAttributes the page asked for.
#[derive(Clone, Copy, Debug)]
pub struct ContextAttributes {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub antialias: bool,
    pub premultiplied_alpha: bool,
    pub preserve_drawing_buffer: bool,
}

impl Default for ContextAttributes {
    fn default() -> Self {
        Self {
            alpha: true,
            depth: true,
            stencil: false,
            antialias: true,
            premultiplied_alpha: true,
            preserve_drawing_buffer: false,
        }
    }
}

/// Pixel size of the drawing buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSize {
    pub width: u32,
    pub height: u32,
}

pub struct GlContext {
    // Field order matters: `gl` function pointers are used while dropping, so
    // the EGL context is declared (and therefore dropped) last.
    pub gl: gl::Gl,
    pub attributes: ContextAttributes,
    pub is_webgl2: bool,
    pub renderer: String,
    pub vendor: String,
    id: u64,
    width: u32,
    height: u32,
    samples: i32,
    fbo: u32,
    color_rb: u32,
    depth_rb: u32,
    resolve_fbo: u32,
    resolve_rb: u32,
    dirty: bool,
    needs_clear: bool,
    /// Dmabuf ring for the zero-copy layer path, created at the first present.
    ring: Option<LayerRing>,
    /// The layer path failed once (or the attributes need a shader pass):
    /// stay on read-back for the life of this context.
    layers_off: bool,
    /// A frame was presented to the layer and no on-demand reader saw it yet.
    presented_unread: bool,
    egl: EglContext,
}

/// One dmabuf-backed buffer the context renders a finished frame into.
struct RingBuffer {
    image: Arc<DmabufImage>,
    egl_image: *mut c_void,
    texture: u32,
    fbo: u32,
}

struct LayerRing {
    api: DmabufApi,
    buffers: Vec<RingBuffer>,
    next: usize,
    last: usize,
    width: u32,
    height: u32,
}

/// Device and driver UUID of the current GL context (`GL_EXT_memory_object`).
fn gl_uuids(gl: &gl::Gl, egl: &EglContext) -> Option<([u8; 16], [u8; 16])> {
    const GL_DEVICE_UUID_EXT: u32 = 0x9597;
    const GL_DRIVER_UUID_EXT: u32 = 0x9598;
    // SAFETY: the context is current (caller contract).
    let extensions = unsafe { gl::get_string(gl, gl::EXTENSIONS) };
    if !extensions.split(' ').any(|name| name == "GL_EXT_memory_object") {
        return None;
    }
    let function = egl.proc_address("glGetUnsignedBytevEXT");
    if function.is_null() {
        return None;
    }
    // SAFETY: the driver returned this address for the named function.
    let get: unsafe extern "system" fn(u32, *mut u8) =
        unsafe { std::mem::transmute::<*const c_void, _>(function) };
    let mut device = [0u8; 16];
    let mut driver = [0u8; 16];
    // SAFETY: each query writes 16 bytes into a 16-byte array.
    unsafe {
        get(GL_DEVICE_UUID_EXT, device.as_mut_ptr());
        get(GL_DRIVER_UUID_EXT, driver.as_mut_ptr());
    }
    Some((device, driver))
}

/// Refuse unless the current GL context is the window's Vulkan device and
/// driver build. Uses the UUIDs; when the GL driver cannot report them, the
/// DRM render node of its EGL device; when neither is known, refuses.
pub(crate) fn verify_same_gpu(gl: &gl::Gl, egl: &EglContext, device: &wgpu::Device) -> Result<(), String> {
    let vulkan = aries_gpu_layer::vulkan_identity(device)
        .ok_or_else(|| "the window renderer is not a hardware Vulkan device".to_owned())?;
    if let Some((device_uuid, driver_uuid)) = gl_uuids(gl, egl) {
        return if vulkan.matches_uuids(device_uuid, driver_uuid) {
            Ok(())
        } else {
            Err("the GL driver is not the window's GPU and driver build (UUID mismatch)".to_owned())
        };
    }
    match egl.drm_render_node() {
        Some(node) if vulkan.matches_render_node(node) => Ok(()),
        Some(node) => Err(format!("GL render node {node:?} is not the window's GPU {:?}", vulkan.render_node)),
        None => Err("cannot tell which GPU the GL driver uses (no UUID, no render node)".to_owned()),
    }
}

impl GlContext {
    /// Create a context with a `width` x `height` drawing buffer.
    pub fn new(
        attributes: ContextAttributes,
        is_webgl2: bool,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        let id = NEXT_CONTEXT_ID.fetch_add(1, Ordering::Relaxed);
        let egl = EglContext::new(id)?;
        if !egl.make_current() {
            return Err("eglMakeCurrent failed".to_owned());
        }
        let gl = gl::Gl::load(&|name| egl.proc_address(name))?;
        // SAFETY: the context was just made current on this thread.
        let (renderer, vendor, version) = unsafe {
            (
                gl::get_string(&gl, gl::RENDERER),
                gl::get_string(&gl, gl::VENDOR),
                gl::get_string(&gl, gl::VERSION),
            )
        };
        if !version.contains("OpenGL ES 3") {
            return Err(format!("the driver gave {version:?}, OpenGL ES 3 is required"));
        }
        let mut context = Self {
            gl,
            attributes,
            is_webgl2,
            renderer,
            vendor,
            id,
            width: 0,
            height: 0,
            samples: 0,
            fbo: 0,
            color_rb: 0,
            depth_rb: 0,
            resolve_fbo: 0,
            resolve_rb: 0,
            dirty: false,
            needs_clear: false,
            ring: None,
            layers_off: false,
            presented_unread: false,
            egl,
        };
        context.allocate_drawing_buffer(width.max(1), height.max(1))?;
        // A fresh drawing buffer is cleared to transparent black. Bind it the
        // way a WebGL page expects (framebuffer 0 maps to our fbo).
        context.bind_default_framebuffer(gl::FRAMEBUFFER);
        // SAFETY: context is current.
        unsafe {
            (context.gl.Viewport)(0, 0, context.width as i32, context.height as i32);
            (context.gl.Scissor)(0, 0, context.width as i32, context.height as i32);
        }
        Ok(context)
    }

    /// Fill the drawing buffer with one opaque colour and mark it dirty.
    /// Used by the start-up probe.
    pub(crate) fn fill_for_probe(&mut self, rgba: [f32; 4]) {
        let gl = &self.gl;
        // SAFETY: context is current (the probe calls `make_current` first).
        unsafe {
            (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, self.fbo);
            (gl.Disable)(gl::SCISSOR_TEST);
            (gl.ColorMask)(1, 1, 1, 1);
            (gl.ClearColor)(rgba[0], rgba[1], rgba[2], rgba[3]);
            (gl.Clear)(gl::COLOR_BUFFER_BIT);
        }
        self.dirty = true;
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn size(&self) -> FrameSize {
        FrameSize {
            width: self.width,
            height: self.height,
        }
    }

    /// Bind this context on the calling thread. Call before any GL work.
    pub fn make_current(&self) -> bool {
        self.egl.make_current()
    }

    /// The framebuffer the page sees as "the canvas" (WebGL's framebuffer null).
    pub fn default_framebuffer(&self) -> u32 {
        self.fbo
    }

    pub fn bind_default_framebuffer(&self, target: u32) {
        // SAFETY: context is current (caller contract of make_current).
        unsafe { (self.gl.BindFramebuffer)(target, self.fbo) }
    }


    /// True when the drawing buffer is multisampled.
    pub fn is_multisampled(&self) -> bool {
        self.samples > 0
    }

    /// Framebuffer name to read the drawing buffer from. A multisampled
    /// buffer is first resolved into a single-sample one, because
    /// `glReadPixels` cannot read from multisampled storage.
    pub fn resolve_for_read(&self) -> u32 {
        if self.samples == 0 {
            return self.fbo;
        }
        let gl = &self.gl;
        let (w, h) = (self.width as i32, self.height as i32);
        let mut draw_fbo = 0;
        let mut read_fbo = 0;
        // SAFETY: context is current (caller contract); pointers are live locals.
        unsafe {
            (gl.GetIntegerv)(FRAMEBUFFER_BINDING, &mut draw_fbo);
            (gl.GetIntegerv)(READ_FRAMEBUFFER_BINDING, &mut read_fbo);
            let scissor = (gl.IsEnabled)(gl::SCISSOR_TEST) != 0;
            (gl.Disable)(gl::SCISSOR_TEST);
            (gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, self.fbo);
            (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, self.resolve_fbo);
            (gl.BlitFramebuffer)(0, 0, w, h, 0, 0, w, h, gl::COLOR_BUFFER_BIT, gl::NEAREST);
            (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, draw_fbo as u32);
            (gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, read_fbo as u32);
            if scissor {
                (gl.Enable)(gl::SCISSOR_TEST);
            }
        }
        self.resolve_fbo
    }

    /// Change the drawing buffer size, keeping all page GL state bindings.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        let (width, height) = (width.max(1), height.max(1));
        if width == self.width && height == self.height {
            return Ok(());
        }
        if !self.make_current() {
            return Err("eglMakeCurrent failed".to_owned());
        }
        // The ring is sized for the old drawing buffer; the next present
        // builds a new one.
        self.free_ring();
        let old_fbo = self.fbo;
        let mut draw_fbo = 0;
        let mut read_fbo = 0;
        let mut renderbuffer = 0;
        // SAFETY: context is current.
        unsafe {
            (self.gl.GetIntegerv)(FRAMEBUFFER_BINDING, &mut draw_fbo);
            (self.gl.GetIntegerv)(READ_FRAMEBUFFER_BINDING, &mut read_fbo);
            (self.gl.GetIntegerv)(RENDERBUFFER_BINDING, &mut renderbuffer);
        }
        self.free_drawing_buffer();
        let result = self.allocate_drawing_buffer(width, height);
        // A binding that pointed at the old default fbo now points at the new one.
        let remap = |bound: i32| {
            if bound as u32 == old_fbo { self.fbo } else { bound as u32 }
        };
        // SAFETY: context is current.
        unsafe {
            (self.gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, remap(draw_fbo));
            (self.gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, remap(read_fbo));
            (self.gl.BindRenderbuffer)(gl::RENDERBUFFER, renderbuffer as u32);
        }
        result
    }

    fn free_drawing_buffer(&mut self) {
        // SAFETY: context is current.
        unsafe {
            for fbo in [self.fbo, self.resolve_fbo] {
                if fbo != 0 {
                    (self.gl.DeleteFramebuffers)(1, &fbo);
                }
            }
            for rb in [self.color_rb, self.depth_rb, self.resolve_rb] {
                if rb != 0 {
                    (self.gl.DeleteRenderbuffers)(1, &rb);
                }
            }
        }
        self.fbo = 0;
        self.color_rb = 0;
        self.depth_rb = 0;
        self.resolve_fbo = 0;
        self.resolve_rb = 0;
    }

    fn allocate_drawing_buffer(&mut self, width: u32, height: u32) -> Result<(), String> {
        let samples = if self.attributes.antialias {
            let mut max_samples = 0;
            // SAFETY: context is current.
            unsafe { (self.gl.GetIntegerv)(gl::MAX_SAMPLES, &mut max_samples) };
            max_samples.min(4)
        } else {
            0
        };
        if self.try_allocate(width, height, samples) {
            return Ok(());
        }
        self.free_drawing_buffer();
        if samples > 0 && self.try_allocate(width, height, 0) {
            return Ok(());
        }
        self.free_drawing_buffer();
        Err(format!("could not allocate a {width}x{height} drawing buffer"))
    }

    fn try_allocate(&mut self, width: u32, height: u32, samples: i32) -> bool {
        let gl = &self.gl;
        let (w, h) = (width as i32, height as i32);
        let use_depth = self.attributes.depth || self.attributes.stencil;
        let depth_format = if self.attributes.stencil {
            gl::DEPTH24_STENCIL8
        } else {
            DEPTH_COMPONENT24
        };
        let mut fbo = 0;
        let mut color = 0;
        let mut depth = 0;
        let mut resolve_fbo = 0;
        let mut resolve_rb = 0;
        // SAFETY: context is current; all pointers are to live locals.
        let complete = unsafe {
            (gl.GenFramebuffers)(1, &mut fbo);
            (gl.GenRenderbuffers)(1, &mut color);
            (gl.BindRenderbuffer)(gl::RENDERBUFFER, color);
            if samples > 0 {
                (gl.RenderbufferStorageMultisample)(gl::RENDERBUFFER, samples, gl::RGBA8, w, h);
            } else {
                (gl.RenderbufferStorage)(gl::RENDERBUFFER, gl::RGBA8, w, h);
            }
            (gl.BindFramebuffer)(gl::FRAMEBUFFER, fbo);
            (gl.FramebufferRenderbuffer)(
                gl::FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::RENDERBUFFER,
                color,
            );
            if use_depth {
                (gl.GenRenderbuffers)(1, &mut depth);
                (gl.BindRenderbuffer)(gl::RENDERBUFFER, depth);
                if samples > 0 {
                    (gl.RenderbufferStorageMultisample)(gl::RENDERBUFFER, samples, depth_format, w, h);
                } else {
                    (gl.RenderbufferStorage)(gl::RENDERBUFFER, depth_format, w, h);
                }
                let attachment = if self.attributes.stencil {
                    gl::DEPTH_STENCIL_ATTACHMENT
                } else {
                    gl::DEPTH_ATTACHMENT
                };
                (gl.FramebufferRenderbuffer)(gl::FRAMEBUFFER, attachment, gl::RENDERBUFFER, depth);
            }
            let mut complete = (gl.CheckFramebufferStatus)(gl::FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE;
            if complete && samples > 0 {
                // Single-sample target the multisampled buffer resolves into.
                (gl.GenFramebuffers)(1, &mut resolve_fbo);
                (gl.GenRenderbuffers)(1, &mut resolve_rb);
                (gl.BindRenderbuffer)(gl::RENDERBUFFER, resolve_rb);
                (gl.RenderbufferStorage)(gl::RENDERBUFFER, gl::RGBA8, w, h);
                (gl.BindFramebuffer)(gl::FRAMEBUFFER, resolve_fbo);
                (gl.FramebufferRenderbuffer)(
                    gl::FRAMEBUFFER,
                    gl::COLOR_ATTACHMENT0,
                    gl::RENDERBUFFER,
                    resolve_rb,
                );
                complete = (gl.CheckFramebufferStatus)(gl::FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE;
            }
            (gl.BindRenderbuffer)(gl::RENDERBUFFER, 0);
            (gl.BindFramebuffer)(gl::FRAMEBUFFER, 0);
            complete
        };
        self.fbo = fbo;
        self.color_rb = color;
        self.depth_rb = depth;
        self.resolve_fbo = resolve_fbo;
        self.resolve_rb = resolve_rb;
        if !complete {
            return false;
        }
        self.width = width;
        self.height = height;
        self.samples = samples;
        // A new buffer starts transparent black; the next present shows that.
        self.clear_drawing_buffer();
        self.dirty = true;
        self.needs_clear = false;
        true
    }

    /// Clear color, depth and stencil of the drawing buffer to the WebGL
    /// defaults, then restore every piece of state that was touched.
    fn clear_drawing_buffer(&self) {
        let gl = &self.gl;
        let mut draw_fbo = 0;
        let mut color_mask = [0u8; 4];
        let mut depth_mask = 0u8;
        let mut stencil_mask = 0;
        let mut clear_color = [0f32; 4];
        let mut clear_depth = 0f32;
        let mut clear_stencil = 0;
        // SAFETY: context is current; all pointers are to live locals.
        unsafe {
            (gl.GetIntegerv)(FRAMEBUFFER_BINDING, &mut draw_fbo);
            (gl.GetBooleanv)(COLOR_WRITEMASK, color_mask.as_mut_ptr());
            (gl.GetBooleanv)(DEPTH_WRITEMASK, &mut depth_mask);
            (gl.GetIntegerv)(STENCIL_WRITEMASK, &mut stencil_mask);
            (gl.GetFloatv)(COLOR_CLEAR_VALUE, clear_color.as_mut_ptr());
            (gl.GetFloatv)(DEPTH_CLEAR_VALUE, &mut clear_depth);
            (gl.GetIntegerv)(STENCIL_CLEAR_VALUE, &mut clear_stencil);
            let scissor = (gl.IsEnabled)(gl::SCISSOR_TEST) != 0;

            (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, self.fbo);
            (gl.Disable)(gl::SCISSOR_TEST);
            (gl.ColorMask)(1, 1, 1, 1);
            (gl.DepthMask)(1);
            (gl.StencilMask)(0xFFFF_FFFF);
            (gl.ClearColor)(0.0, 0.0, 0.0, 0.0);
            (gl.ClearDepthf)(1.0);
            (gl.ClearStencil)(0);
            (gl.Clear)(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT);

            (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, draw_fbo as u32);
            if scissor {
                (gl.Enable)(gl::SCISSOR_TEST);
            }
            (gl.ColorMask)(color_mask[0], color_mask[1], color_mask[2], color_mask[3]);
            (gl.DepthMask)(depth_mask);
            (gl.StencilMask)(stencil_mask as u32);
            (gl.ClearColor)(clear_color[0], clear_color[1], clear_color[2], clear_color[3]);
            (gl.ClearDepthf)(clear_depth);
            (gl.ClearStencil)(clear_stencil);
        }
    }

    /// Call before any draw, clear or blit that targets the default
    /// framebuffer. Implements `preserveDrawingBuffer: false`: once a frame was
    /// presented, the next drawing starts from a cleared buffer.
    pub fn begin_default_framebuffer_write(&mut self) {
        if self.needs_clear {
            self.needs_clear = false;
            self.clear_drawing_buffer();
        }
        self.dirty = true;
    }

    /// True when the page drew since the last present (or `read_frame` when
    /// the layer path is not in use).
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// True when `read_frame` has a picture to give. With the layer path this
    /// also covers frames already presented to the window: they stay readable
    /// on demand (`toDataURL` after compositing).
    pub fn has_unread_frame(&self) -> bool {
        self.dirty
            || (self.layered()
                && (self.presented_unread || self.attributes.preserve_drawing_buffer))
    }

    fn layered(&self) -> bool {
        self.ring.is_some() && !self.layers_off
    }

    /// Resolve and read back the drawing buffer as top-down, straight-alpha
    /// RGBA8 (the layout the canvas pixel store uses). Returns `None` when
    /// nothing changed since the last call.
    ///
    /// With the layer path active this is an on-demand read that leaves the
    /// pending frame untouched, so the window still gets it at the next present.
    pub fn read_frame(&mut self) -> Option<Vec<u8>> {
        if !self.has_unread_frame() {
            return None;
        }
        if !self.make_current() {
            return None;
        }
        if !self.layered() {
            let pixels = self.read_buffer(None);
            self.dirty = false;
            self.needs_clear = !self.attributes.preserve_drawing_buffer;
            return Some(self.finish_pixels(pixels, true));
        }
        if self.dirty {
            // Not presented yet: read the live drawing buffer without
            // resetting it, so the next present still publishes it.
            let pixels = self.read_buffer(None);
            self.presented_unread = false;
            return Some(self.finish_pixels(pixels, true));
        }
        // Already presented: read the last presented buffer (top-down).
        let fbo = self.ring.as_ref().map(|ring| ring.buffers[ring.last].fbo)?;
        let pixels = self.read_buffer(Some(fbo));
        self.presented_unread = false;
        Some(self.finish_pixels(pixels, false))
    }

    /// Reads the newest frame again without touching the unread/dirty flags.
    /// The pixels are still in the drawing buffer (or the last presented ring
    /// buffer) until the next draw clears them, so a reader that needs the
    /// frame twice (the canvas backing store after the window already took it)
    /// reads the GPU again instead of the context keeping a full copy of every
    /// frame. Returns `None` when the context cannot be made current.
    pub fn read_last_frame(&mut self) -> Option<Vec<u8>> {
        if !self.make_current() {
            return None;
        }
        if !self.layered() || self.dirty {
            let pixels = self.read_buffer(None);
            return Some(self.finish_pixels(pixels, true));
        }
        let fbo = self.ring.as_ref().map(|ring| ring.buffers[ring.last].fbo)?;
        let pixels = self.read_buffer(Some(fbo));
        Some(self.finish_pixels(pixels, false))
    }

    /// `glReadPixels` of the drawing buffer (resolved first when multisampled),
    /// or of `presented_fbo` when given. Rows come out in GL order.
    fn read_buffer(&self, presented_fbo: Option<u32>) -> Vec<u8> {
        let (w, h) = (self.width as i32, self.height as i32);
        let gl = &self.gl;
        let mut draw_fbo = 0;
        let mut read_fbo = 0;
        let mut pack_buffer = 0;
        let mut alignment = 0;
        let mut row_length = 0;
        let mut skip_pixels = 0;
        let mut skip_rows = 0;
        let mut pixels = vec![0u8; self.width as usize * self.height as usize * 4];
        // SAFETY: context is current; `pixels` has room for w*h RGBA8 pixels.
        unsafe {
            (gl.GetIntegerv)(FRAMEBUFFER_BINDING, &mut draw_fbo);
            (gl.GetIntegerv)(READ_FRAMEBUFFER_BINDING, &mut read_fbo);
            (gl.GetIntegerv)(PIXEL_PACK_BUFFER_BINDING, &mut pack_buffer);
            (gl.GetIntegerv)(PACK_ALIGNMENT, &mut alignment);
            (gl.GetIntegerv)(PACK_ROW_LENGTH, &mut row_length);
            (gl.GetIntegerv)(PACK_SKIP_PIXELS, &mut skip_pixels);
            (gl.GetIntegerv)(PACK_SKIP_ROWS, &mut skip_rows);
            let scissor = (gl.IsEnabled)(gl::SCISSOR_TEST) != 0;
            (gl.Disable)(gl::SCISSOR_TEST);

            let source = if let Some(fbo) = presented_fbo {
                fbo
            } else if self.samples > 0 {
                (gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, self.fbo);
                (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, self.resolve_fbo);
                (gl.BlitFramebuffer)(0, 0, w, h, 0, 0, w, h, gl::COLOR_BUFFER_BIT, gl::NEAREST);
                self.resolve_fbo
            } else {
                self.fbo
            };
            (gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, source);
            (gl.BindBuffer)(PIXEL_PACK_BUFFER, 0);
            (gl.PixelStorei)(PACK_ALIGNMENT, 4);
            (gl.PixelStorei)(PACK_ROW_LENGTH, 0);
            (gl.PixelStorei)(PACK_SKIP_PIXELS, 0);
            (gl.PixelStorei)(PACK_SKIP_ROWS, 0);
            (gl.ReadPixels)(
                0,
                0,
                w,
                h,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                pixels.as_mut_ptr().cast::<c_void>(),
            );

            (gl.PixelStorei)(PACK_ALIGNMENT, alignment);
            (gl.PixelStorei)(PACK_ROW_LENGTH, row_length);
            (gl.PixelStorei)(PACK_SKIP_PIXELS, skip_pixels);
            (gl.PixelStorei)(PACK_SKIP_ROWS, skip_rows);
            (gl.BindBuffer)(PIXEL_PACK_BUFFER, pack_buffer as u32);
            (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, draw_fbo as u32);
            (gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, read_fbo as u32);
            if scissor {
                (gl.Enable)(gl::SCISSOR_TEST);
            }
        }
        pixels
    }

    // --- zero-copy layer path -----------------------------------------------

    /// Copy the finished drawing buffer on the GPU into the next free dmabuf
    /// buffer and publish it to `slot`. Call at the frame boundary (when the
    /// host composites), never in the middle of a page's drawing.
    ///
    /// `Unavailable` means this context cannot use layers; the caller then
    /// falls back to `read_frame`.
    pub fn present_to_slot(&mut self, slot: &LayerSlot) -> LayerPresent {
        if self.layers_off {
            return LayerPresent::Unavailable;
        }
        if !self.dirty {
            return LayerPresent::Unchanged;
        }
        // A translucent, non-premultiplied buffer needs a shader pass to
        // premultiply; that case keeps the read-back path.
        if self.attributes.alpha && !self.attributes.premultiplied_alpha {
            self.layers_off = true;
            return LayerPresent::Unavailable;
        }
        // EGL dmabuf sharing is opt-in (`ARIES_GPU_LAYERS=1`), see
        // `aries_gpu_layer::interop_enabled`.
        if !aries_gpu_layer::interop_enabled() {
            self.layers_off = true;
            return LayerPresent::Unavailable;
        }
        let Some(gpu) = aries_gpu_layer::shared_gpu() else {
            return LayerPresent::Unavailable;
        };
        // GL calls need a current context; without one the driver aborts.
        if !self.make_current() {
            self.layers_off = true;
            return LayerPresent::Unavailable;
        }
        if let Err(error) = self.ensure_ring(&gpu) {
            eprintln!("aries-webgl: zero-copy layers unavailable, using read-back: {error}");
            self.layers_off = true;
            self.free_ring();
            return LayerPresent::Unavailable;
        }
        let Some(index) = self.free_buffer() else {
            return LayerPresent::Busy;
        };
        let fence = self.copy_into_buffer(index);
        let (image, width, height) = {
            let Some(ring) = self.ring.as_mut() else {
                return LayerPresent::Unavailable;
            };
            ring.last = index;
            ring.next = (index + 1) % ring.buffers.len();
            (ring.buffers[index].image.clone(), ring.width, ring.height)
        };
        slot.publish(LayerFrame {
            image: LayerImage::Dmabuf(image),
            width,
            height,
            fence,
            keep_alive: None,
            serial: 0,
        });
        self.dirty = false;
        self.needs_clear = !self.attributes.preserve_drawing_buffer;
        self.presented_unread = true;
        LayerPresent::New
    }

    /// First ring buffer, starting at `next`, that neither the slot nor the
    /// window still holds.
    fn free_buffer(&self) -> Option<usize> {
        let ring = self.ring.as_ref()?;
        (0..ring.buffers.len())
            .map(|step| (ring.next + step) % ring.buffers.len())
            .find(|index| Arc::strong_count(&ring.buffers[*index].image) == 1)
    }

    fn ensure_ring(&mut self, gpu: &SharedGpu) -> Result<(), String> {
        if let Some(ring) = &self.ring
            && ring.width == self.width
            && ring.height == self.height
        {
            return Ok(());
        }
        self.free_ring();
        let api = self
            .egl
            .dmabuf_api()
            .ok_or_else(|| "EGL has no dmabuf import".to_owned())?;
        // The GL driver must be the same device and the same driver build as
        // the window's Vulkan device (UUIDs, not vendor names).
        self.verify_same_gpu(&gpu.device)?;
        if !api.supports_modifier(aries_gpu_layer::DRM_FORMAT_ABGR8888, aries_gpu_layer::DRM_FORMAT_MOD_LINEAR) {
            return Err("EGL cannot import a linear RGBA dmabuf".to_owned());
        }
        // SAFETY: context is current.
        let extensions = unsafe { gl::get_string(&self.gl, gl::EXTENSIONS) };
        if !extensions.split(' ').any(|name| name == "GL_OES_EGL_image") {
            return Err("GL_OES_EGL_image is missing".to_owned());
        }
        let mut buffers = Vec::with_capacity(RING_LEN);
        for _ in 0..RING_LEN {
            match self.new_ring_buffer(&api, gpu) {
                Ok(buffer) => buffers.push(buffer),
                Err(error) => {
                    self.free_buffers(&api, buffers);
                    return Err(error);
                }
            }
        }
        self.ring = Some(LayerRing {
            api,
            buffers,
            next: 0,
            last: 0,
            width: self.width,
            height: self.height,
        });
        Ok(())
    }

    fn verify_same_gpu(&self, device: &wgpu::Device) -> Result<(), String> {
        verify_same_gpu(&self.gl, &self.egl, device)
    }

    fn new_ring_buffer(&self, api: &DmabufApi, gpu: &SharedGpu) -> Result<RingBuffer, String> {
        let image = DmabufImage::allocate(&gpu.device, self.width, self.height)?;
        let egl_image = api.import(
            image.fd.as_raw_fd(),
            image.width,
            image.height,
            image.stride,
            image.offset,
            image.fourcc,
            image.modifier,
        )?;
        let gl = &self.gl;
        let mut texture = 0;
        let mut fbo = 0;
        let mut bound_texture = 0;
        let mut bound_fbo = 0;
        // SAFETY: context is current; pointers are live locals.
        let complete = unsafe {
            (gl.GetIntegerv)(TEXTURE_BINDING_2D, &mut bound_texture);
            (gl.GetIntegerv)(FRAMEBUFFER_BINDING, &mut bound_fbo);
            (gl.GenTextures)(1, &mut texture);
            (gl.BindTexture)(TEXTURE_2D, texture);
            (gl.GetError)();
            api.bind_to_texture(egl_image);
            (gl.GenFramebuffers)(1, &mut fbo);
            (gl.BindFramebuffer)(gl::FRAMEBUFFER, fbo);
            (gl.FramebufferTexture2D)(gl::FRAMEBUFFER, gl::COLOR_ATTACHMENT0, TEXTURE_2D, texture, 0);
            let bind_failed = (gl.GetError)() != 0;
            let complete = !bind_failed
                && (gl.CheckFramebufferStatus)(gl::FRAMEBUFFER) == gl::FRAMEBUFFER_COMPLETE;
            (gl.BindFramebuffer)(gl::FRAMEBUFFER, bound_fbo as u32);
            (gl.BindTexture)(TEXTURE_2D, bound_texture as u32);
            complete
        };
        let buffer = RingBuffer { image: Arc::new(image), egl_image, texture, fbo };
        if complete {
            Ok(buffer)
        } else {
            self.free_buffers(api, vec![buffer]);
            Err("the dmabuf image is not renderable".to_owned())
        }
    }

    /// Blit the drawing buffer into ring buffer `index` (resolving MSAA and
    /// flipping to top-down), make alpha opaque for `alpha: false`, and return
    /// the fence that tells when the GPU finished.
    fn copy_into_buffer(&self, index: usize) -> Option<std::os::fd::OwnedFd> {
        let ring = self.ring.as_ref()?;
        let target = ring.buffers[index].fbo;
        let (w, h) = (self.width as i32, self.height as i32);
        let gl = &self.gl;
        let mut draw_fbo = 0;
        let mut read_fbo = 0;
        let mut color_mask = [0u8; 4];
        let mut clear_color = [0f32; 4];
        // SAFETY: context is current; pointers are live locals.
        unsafe {
            (gl.GetIntegerv)(FRAMEBUFFER_BINDING, &mut draw_fbo);
            (gl.GetIntegerv)(READ_FRAMEBUFFER_BINDING, &mut read_fbo);
            (gl.GetBooleanv)(COLOR_WRITEMASK, color_mask.as_mut_ptr());
            (gl.GetFloatv)(COLOR_CLEAR_VALUE, clear_color.as_mut_ptr());
            let scissor = (gl.IsEnabled)(gl::SCISSOR_TEST) != 0;
            (gl.Disable)(gl::SCISSOR_TEST);

            let source = if self.samples > 0 {
                // A multisample resolve cannot flip in the same blit.
                (gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, self.fbo);
                (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, self.resolve_fbo);
                (gl.BlitFramebuffer)(0, 0, w, h, 0, 0, w, h, gl::COLOR_BUFFER_BIT, gl::NEAREST);
                self.resolve_fbo
            } else {
                self.fbo
            };
            (gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, source);
            (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, target);
            // Destination rows reversed: GL's bottom-up becomes top-down.
            (gl.BlitFramebuffer)(0, 0, w, h, 0, h, w, 0, gl::COLOR_BUFFER_BIT, gl::NEAREST);
            if !self.attributes.alpha {
                // The page asked for no alpha channel: show it as opaque.
                (gl.ColorMask)(0, 0, 0, 1);
                (gl.ClearColor)(0.0, 0.0, 0.0, 1.0);
                (gl.Clear)(gl::COLOR_BUFFER_BIT);
                (gl.ColorMask)(color_mask[0], color_mask[1], color_mask[2], color_mask[3]);
                (gl.ClearColor)(clear_color[0], clear_color[1], clear_color[2], clear_color[3]);
            }
            (gl.BindFramebuffer)(gl::DRAW_FRAMEBUFFER, draw_fbo as u32);
            (gl.BindFramebuffer)(gl::READ_FRAMEBUFFER, read_fbo as u32);
            if scissor {
                (gl.Enable)(gl::SCISSOR_TEST);
            }
        }
        // SAFETY: context is current.
        let fence = ring.api.fence_fd(|| unsafe { (gl.Flush)() });
        if fence.is_none() {
            // No native fence: wait on the GPU so the window never samples a
            // half-written buffer. Still no pixel copy.
            // SAFETY: context is current.
            unsafe { (gl.Finish)() };
        }
        fence
    }

    fn free_ring(&mut self) {
        if let Some(mut ring) = self.ring.take() {
            // Pending GPU writes into a buffer must finish before its EGL
            // image and texture are destroyed.
            // SAFETY: callers make the context current first.
            unsafe { (self.gl.Finish)() };
            let buffers = std::mem::take(&mut ring.buffers);
            self.free_buffers(&ring.api, buffers);
        }
    }

    fn free_buffers(&self, api: &DmabufApi, buffers: Vec<RingBuffer>) {
        for buffer in buffers {
            // SAFETY: context is current (callers make it current).
            unsafe {
                (self.gl.DeleteFramebuffers)(1, &buffer.fbo);
                (self.gl.DeleteTextures)(1, &buffer.texture);
            }
            api.destroy(buffer.egl_image);
        }
    }

    /// Flip GL's bottom-up rows (unless already top-down, as in a presented
    /// dmabuf buffer) and convert to straight alpha.
    fn finish_pixels(&self, mut pixels: Vec<u8>, flip: bool) -> Vec<u8> {
        let row = self.width as usize * 4;
        let height = self.height as usize;
        for y in 0..if flip { height / 2 } else { 0 } {
            let (top, bottom) = pixels.split_at_mut((height - 1 - y) * row);
            top[y * row..(y + 1) * row].swap_with_slice(&mut bottom[..row]);
        }
        if !self.attributes.alpha {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        } else if self.attributes.premultiplied_alpha {
            for pixel in pixels.chunks_exact_mut(4) {
                let alpha = u32::from(pixel[3]);
                if alpha != 0 && alpha != 255 {
                    for channel in &mut pixel[..3] {
                        *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                    }
                }
            }
        }
        pixels
    }
}

impl Drop for GlContext {
    fn drop(&mut self) {
        if self.make_current() {
            self.free_ring();
            self.free_drawing_buffer();
        }
    }
}
