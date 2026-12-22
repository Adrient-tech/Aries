//! GPU layers in the window: canvas, video and page pictures drawn straight
//! from GPU memory, with no CPU copy.
//!
//! The page paints each GPU canvas or video as a transparent hole and
//! publishes, with every viewport frame, a short list of layers (transform,
//! clips, opacity, paint order) and, when content is painted over a layer, a
//! few extra page-image segments. Every display frame this file draws, in
//! order: the base page image, then for each segment gap the layers that belong
//! there, then the next segment.
//!
//! GPUI already draws wgpu textures (`SurfaceSource::Texture`) on Linux with the
//! window's own device, so no GPUI patch is needed. A layer that only needs
//! scale and translation goes to GPUI as it is. Any other layer (opacity below
//! 1, rounded or rotated clips, rotation, skew, flips) first goes through a
//! small compositor pass on the same device that applies the transform, the
//! clips (signed distance to rounded rectangles) and the opacity, and writes a
//! premultiplied RGBA texture of the layer's visible box, which GPUI then draws.
//!
//! Two things are needed from the app:
//! - the window's device and queue, shared with the page side so WebGPU renders
//!   on it and WebGL allocates its dmabuf buffers on it (`publish_device`);
//! - device features and limits that WebGPU pages expect, requested before the
//!   window opens (`device_requirements`).
//!
//! `ARIES_GPU_LAYERS=0` turns all of it off.

use std::{collections::HashMap, rc::Rc, sync::Arc};

use aries_core::page::gpu_layers::{GpuLayer, OverlaySegment, ShapeClip};
use aries_gpu_layer::GpuPageImage;
use gpui::{
    BgraImage, Bounds, ContentMask, Context, DevicePixels, PaintQuad, Pixels, SurfaceSource,
    Window, point, px, rgb, size,
};
use tokio::sync::watch;

/// WebGPU features a page may ask for, requested on the window device when
/// the adapter has them.
fn wanted_features() -> wgpu::Features {
    wgpu::Features::DEPTH_CLIP_CONTROL
        | wgpu::Features::DEPTH32FLOAT_STENCIL8
        | wgpu::Features::TEXTURE_COMPRESSION_BC
        | wgpu::Features::TEXTURE_COMPRESSION_ETC2
        | wgpu::Features::TEXTURE_COMPRESSION_ASTC
        | wgpu::Features::TIMESTAMP_QUERY
        | wgpu::Features::INDIRECT_FIRST_INSTANCE
        | wgpu::Features::SHADER_F16
        | wgpu::Features::RG11B10UFLOAT_RENDERABLE
        | wgpu::Features::BGRA8UNORM_STORAGE
        | wgpu::Features::FLOAT32_FILTERABLE
}

/// Requirements to hand to `cx.set_gpu_requirements(..)` before the first
/// window opens, so the window device can also serve WebGPU pages and GPU
/// raster (full adapter limits plus the optional features the adapter has).
/// `None` when layers are off or no adapter is found.
///
/// This probes with its own short-lived wgpu instance. If the window renderer
/// later picks a different GPU (hybrid laptops), the page sees the limits of
/// the device it really got, so a mismatch only costs WebGPU headroom.
pub fn device_requirements() -> Option<Box<dyn std::any::Any>> {
    if !aries_gpu_layer::enabled() {
        return None;
    }
    // Vulkan only: the default instance also opens the GL backend, which
    // initialises an EGL display on this thread for nothing and can clash with
    // the window renderer.
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .ok()?;
    // A software adapter cannot share dmabufs with a hardware GL driver.
    if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
        return None;
    }
    Some(Box::new(gpui_wgpu::WgpuDeviceRequirements {
        features: adapter.features() & wanted_features(),
        limits: Some(adapter.limits()),
    }))
}

/// Minimal executor for the one future above (avoids a new dependency).
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        std::thread::yield_now();
    }
}

// --- compositor -----------------------------------------------------------------

/// Uniforms of one compositor pass. Layout matches `Params` in the shader.
#[repr(C)]
#[derive(Clone, Copy)]
struct ClipParams {
    inverse: [[f32; 4]; 2],
    rect: [f32; 4],
    radii_x: [f32; 4],
    radii_y: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Params {
    css_from_pos: [[f32; 4]; 2],
    uv_from_css: [[f32; 4]; 2],
    clips: [ClipParams; 2],
    /// x: opacity, y: 1 when the source has straight alpha, z: clip count.
    misc: [f32; 4],
}

const SHADER: &str = r#"
struct Clip {
    inv: array<vec4<f32>, 2>,
    rect: vec4<f32>,
    rx: vec4<f32>,
    ry: vec4<f32>,
};
struct Params {
    css_from_pos: array<vec4<f32>, 2>,
    uv_from_css: array<vec4<f32>, 2>,
    clips: array<Clip, 2>,
    misc: vec4<f32>,
};
@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var source_texture: texture_2d<f32>;
@group(0) @binding(2) var source_sampler: sampler;

fn apply(m: array<vec4<f32>, 2>, v: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(
        m[0].x * v.x + m[0].y * v.y + m[0].z,
        m[1].x * v.x + m[1].y * v.y + m[1].z,
    );
}

// Coverage of one rounded rectangle at a point given in CSS px. Corner radii
// are circles of the mean of the two radii (elliptical corners are rare).
fn clip_coverage(c: Clip, css: vec2<f32>) -> f32 {
    let local = apply(c.inv, css);
    let half_size = c.rect.zw * 0.5;
    let offset = local - (c.rect.xy + half_size);
    var corner = 0;
    if (offset.x >= 0.0) {
        if (offset.y >= 0.0) { corner = 2; } else { corner = 1; }
    } else {
        if (offset.y >= 0.0) { corner = 3; } else { corner = 0; }
    }
    let r = 0.5 * (c.rx[corner] + c.ry[corner]);
    let q = abs(offset) - half_size + vec2<f32>(r, r);
    let distance = min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0, 0.0))) - r;
    let width = max(max(fwidth(local.x), fwidth(local.y)), 1e-6);
    return clamp(0.5 - distance / width, 0.0, 1.0);
}

@vertex
fn vertex_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    var corners = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4<f32>(corners[index], 0.0, 1.0);
}

@fragment
fn fragment_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let css = apply(p.css_from_pos, position.xy);
    let uv = apply(p.uv_from_css, css);
    let step = max(fwidth(uv), vec2<f32>(1e-6, 1e-6));
    let inside = clamp(
        min(min(uv.x, 1.0 - uv.x) / step.x, min(uv.y, 1.0 - uv.y) / step.y) + 0.5,
        0.0,
        1.0,
    );
    var color = textureSampleLevel(source_texture, source_sampler, clamp(uv, vec2(0.0), vec2(1.0)), 0.0);
    if (p.misc.y > 0.5) {
        color = vec4<f32>(color.rgb * color.a, color.a);
    }
    var coverage = inside * p.misc.x;
    for (var i = 0u; i < 2u; i = i + 1u) {
        if (f32(i) < p.misc.z) {
            coverage = coverage * clip_coverage(p.clips[i], css);
        }
    }
    return color * coverage;
}
"#;

struct Compositor {
    layout: wgpu::BindGroupLayout,
    /// Writes `Rgba8Unorm` (SDR layers and everything on an SDR swapchain).
    pipeline: wgpu::RenderPipeline,
    /// Writes `Rgba16Float`: HDR video tiles on an HDR swapchain keep their linear light.
    pipeline_float: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

/// True while the window presents an HDR swapchain (`gpui_wgpu::hdr_state`).
fn hdr_output_active() -> bool {
    gpui_wgpu::hdr_state::current().swapchain_hdr
}

/// A layer texture that is an HDR video tile: `Rgba16Float` holding premultiplied linear light
/// (1.0 = SDR reference white) while the window presents HDR. The renderer draws such a tile
/// without tone mapping; every other texture is drawn as before.
fn is_hdr_tile(texture: &wgpu::Texture) -> bool {
    texture.format() == wgpu::TextureFormat::Rgba16Float && hdr_output_active()
}

/// The output texture of one layer, reused while its size stays.
struct Target {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    uniforms: wgpu::Buffer,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

impl Compositor {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("aries layer compositor"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("aries layer compositor"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("aries layer compositor"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let make_pipeline = |format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("aries layer compositor"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vertex_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fragment_main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = make_pipeline(wgpu::TextureFormat::Rgba8Unorm);
        let pipeline_float = make_pipeline(wgpu::TextureFormat::Rgba16Float);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("aries layer compositor"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self { layout, pipeline, pipeline_float, sampler }
    }

    /// Draw `source` through `params` into `target` (sized `size`, recreated
    /// when the size changed).
    fn draw(
        &self,
        gpu: &aries_gpu_layer::SharedGpu,
        target: &mut Option<Target>,
        size: (u32, u32),
        source: &wgpu::Texture,
        params: &Params,
    ) -> bool {
        let device = &gpu.device;
        // A page can ask for any size (a huge CSS transform, a canvas of
        // 0 x 0). Texture creation with such a size is a validation error that
        // aborts the window renderer, so refuse it here.
        let limit = device.limits().max_texture_dimension_2d;
        if size.0 == 0 || size.1 == 0 || size.0 > limit || size.1 > limit {
            return false;
        }
        // The window owns this device's error handler. Catch what these calls
        // raise so one bad layer skips a frame instead of aborting the browser.
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let drawn = self.draw_scoped(gpu, target, size, source, params);
        let memory_error = block_on(memory.pop());
        let validation_error = block_on(validation.pop());
        if let Some(error) = memory_error.or(validation_error) {
            eprintln!("Aries: layer compositor error, layer skipped ({error})");
            *target = None;
            return false;
        }
        drawn
    }

    fn draw_scoped(
        &self,
        gpu: &aries_gpu_layer::SharedGpu,
        target: &mut Option<Target>,
        size: (u32, u32),
        source: &wgpu::Texture,
        params: &Params,
    ) -> bool {
        let device = &gpu.device;
        // Present format of the pass output: float for HDR tiles, so highlights above 1.0 survive.
        let format = if is_hdr_tile(source) {
            wgpu::TextureFormat::Rgba16Float
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        if target.as_ref().is_none_or(|existing| existing.size != size || existing.format != format) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("aries layer output"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("aries layer uniforms"),
                size: std::mem::size_of::<Params>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            *target = Some(Target { texture, view, uniforms, size, format });
        }
        let Some(target) = target.as_ref() else {
            return false;
        };
        // SAFETY: `Params` is `repr(C)` plain floats with no padding.
        let bytes = unsafe {
            std::slice::from_raw_parts((params as *const Params).cast::<u8>(), std::mem::size_of::<Params>())
        };
        gpu.queue.write_buffer(&target.uniforms, 0, bytes);
        let source_view = source.create_view(&wgpu::TextureViewDescriptor::default());
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("aries layer compositor"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: target.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&source_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        let mut encoder = device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("aries layer compositor") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("aries layer compositor"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(if format == wgpu::TextureFormat::Rgba16Float {
                &self.pipeline_float
            } else {
                &self.pipeline
            });
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        }
        gpu.queue.submit([encoder.finish()]);
        true
    }
}

/// `[a, b, c, d, e, f]` (CSS matrix order) as the two shader rows.
fn rows(matrix: [f64; 6]) -> [[f64; 3]; 2] {
    let [a, b, c, d, e, f] = matrix;
    [[a, c, e], [b, d, f]]
}

fn compose(outer: [[f64; 3]; 2], inner: [[f64; 3]; 2]) -> [[f64; 3]; 2] {
    // outer(inner(v))
    let mut result = [[0.0; 3]; 2];
    for row in 0..2 {
        result[row][0] = outer[row][0] * inner[0][0] + outer[row][1] * inner[1][0];
        result[row][1] = outer[row][0] * inner[0][1] + outer[row][1] * inner[1][1];
        result[row][2] = outer[row][0] * inner[0][2] + outer[row][1] * inner[1][2] + outer[row][2];
    }
    result
}

fn row_f32(matrix: [[f64; 3]; 2]) -> [[f32; 4]; 2] {
    [
        [matrix[0][0] as f32, matrix[0][1] as f32, matrix[0][2] as f32, 0.0],
        [matrix[1][0] as f32, matrix[1][1] as f32, matrix[1][2] as f32, 0.0],
    ]
}

fn clip_params(clip: &ShapeClip) -> ClipParams {
    ClipParams {
        inverse: row_f32(rows(clip.inverse)),
        rect: clip.rect,
        radii_x: [clip.radii[0][0], clip.radii[1][0], clip.radii[2][0], clip.radii[3][0]],
        radii_y: [clip.radii[0][1], clip.radii[1][1], clip.radii[2][1], clip.radii[3][1]],
    }
}

// --- painter ----------------------------------------------------------------------

/// One overlay segment as GPUI image: replaced when its version changes.
struct OverlayImage {
    version: u64,
    image: Rc<BgraImage>,
}

/// Draws the layers of the newest viewport frame.
pub struct GpuLayerPainter {
    layers: Vec<GpuLayer>,
    overlays: Vec<Option<OverlaySegment>>,
    overlay_images: Vec<Option<OverlayImage>>,
    page: Option<Arc<GpuPageImage>>,
    targets: HashMap<u32, Option<Target>>,
    compositor: Option<Compositor>,
    published: bool,
    /// Page background (0xRRGGBB) that fills the part of a resized view the
    /// native-size page texture does not cover. A GPU frame has no CPU pixels
    /// to sample, so the surface passes the colour it sampled from the last
    /// CPU frame (`set_background`); white until then.
    background: u32,
    /// Compositor tile outputs and uploaded CPU tiles, by tile key.
    tile_targets: HashMap<u64, Option<Target>>,
    uploads: HashMap<u64, wgpu::Texture>,
    compositor_used: std::collections::HashSet<u64>,
}

/// Key of the page image in `targets` (layer ids stay below 2^24).
const PAGE_KEY: u32 = u32::MAX;

impl GpuLayerPainter {
    /// Wire the frame wake-up: when any canvas publishes a frame, the surface
    /// repaints at the next display frame, even if the page paints nothing.
    pub fn new<T: 'static>(window: &mut Window, cx: &mut Context<T>) -> Self {
        if aries_gpu_layer::enabled() {
            let (sender, mut receiver) = watch::channel(0u64);
            aries_gpu_layer::set_frame_waker(Some(Arc::new(move || {
                sender.send_modify(|count| *count = count.wrapping_add(1));
            })));
            cx.spawn_in(window, async move |view, cx| {
                while receiver.changed().await.is_ok() {
                    let alive = cx
                        .update(|_, cx| view.update(cx, |_, cx| cx.notify()).is_ok())
                        .unwrap_or(false);
                    if !alive {
                        break;
                    }
                }
            })
            .detach();
        }
        Self {
            layers: Vec::new(),
            overlays: Vec::new(),
            overlay_images: Vec::new(),
            page: None,
            targets: HashMap::new(),
            compositor: None,
            published: false,
            background: 0xffffff,
            tile_targets: HashMap::new(),
            uploads: HashMap::new(),
            compositor_used: std::collections::HashSet::new(),
        }
    }

    /// Replace the layer list, overlay segments and GPU page image (a new
    /// viewport frame arrived).
    pub fn set(
        &mut self,
        layers: &[GpuLayer],
        overlays: &[Option<OverlaySegment>],
        page: Option<&Arc<GpuPageImage>>,
    ) {
        self.layers.clear();
        self.layers.extend_from_slice(layers);
        self.overlays.clear();
        self.overlays.extend_from_slice(overlays);
        self.page = page.cloned();
    }

    /// True when the newest frame came as a GPU page image.
    pub fn has_page_image(&self) -> bool {
        self.page.is_some()
    }

    /// Forget everything and release the overlay images.
    pub fn clear(&mut self, window: &mut Window) {
        self.layers.clear();
        self.overlays.clear();
        self.page = None;
        self.targets.clear();
        self.tile_targets.clear();
        self.uploads.clear();
        for image in self.overlay_images.drain(..).flatten() {
            window.drop_bgra_image(&image.image);
        }
    }

    /// Give the page side the window's device (once, and again after a device
    /// loss).
    fn publish_device(&mut self, window: &Window) -> Option<aries_gpu_layer::SharedGpu> {
        let lost = window.gpu_device_lost() == Some(true);
        if lost && self.published {
            aries_gpu_layer::set_shared_gpu(None);
            self.published = false;
            self.compositor = None;
            self.targets.clear();
            self.tile_targets.clear();
            self.uploads.clear();
        }
        if lost || !aries_gpu_layer::enabled() {
            return None;
        }
        if !self.published {
            let context = window.gpu_context()?;
            let pair = context.downcast::<(Arc<wgpu::Device>, Arc<wgpu::Queue>)>().ok()?;
            let (device, queue) = *pair;
            aries_gpu_layer::set_shared_gpu(Some(aries_gpu_layer::SharedGpu { device, queue }));
            self.published = true;
        }
        aries_gpu_layer::shared_gpu()
    }

    /// Draw the GPU page image (when the frame has one). Returns false when
    /// there is none or it could not be drawn, so the caller paints the CPU
    /// image instead.
    pub fn paint_page(&mut self, bounds: Bounds<Pixels>, css: (f32, f32), window: &mut Window) -> bool {
        let Some(page) = self.page.clone() else {
            return false;
        };
        let Some(gpu) = self.publish_device(window) else {
            return false;
        };
        // The texture is drawn at its native size (pixels / scale), anchored
        // top-left and clipped to the view, so a frame that is older than a
        // resize is cut or leaves the background visible, never stretched.
        let full = bounds;
        let scale = window.scale_factor().max(f32::EPSILON);
        let native = size(px(page.width as f32 / scale), px(page.height as f32 / scale));
        let fits = (f32::from(native.width) - f32::from(full.size.width)).abs() < 1.0
            && (f32::from(native.height) - f32::from(full.size.height)).abs() < 1.0;
        let bounds = if fits {
            full
        } else {
            Bounds::new(window.pixel_snap_point(full.origin), native)
        };
        let covers = bounds.size.width >= full.size.width && bounds.size.height >= full.size.height;
        if !covers {
            window.paint_quad(PaintQuad::new(full).background(rgb(self.background)));
        }
        window.with_content_mask(Some(ContentMask { bounds: full, fade_out: Default::default() }), |window| {
            self.paint_page_texture(&page, &gpu, bounds, css, window)
        })
    }

    /// Records the page background colour used behind a native-size frame.
    pub fn set_background(&mut self, background: u32) {
        self.background = background;
    }

    fn paint_page_texture(
        &mut self,
        page: &Arc<GpuPageImage>,
        gpu: &aries_gpu_layer::SharedGpu,
        bounds: Bounds<Pixels>,
        css: (f32, f32),
        window: &mut Window,
    ) -> bool {
        if page.is_directly_drawable() {
            window.paint_surface(bounds, texture_source(&page.texture, page.width, page.height));
            return true;
        }
        // Straight alpha: premultiply on the GPU first.
        let compositor = self.compositor.get_or_insert_with(|| Compositor::new(&gpu.device));
        let target = self.targets.entry(PAGE_KEY).or_default();
        let (width, height) = (page.width, page.height);
        let params = Params {
            // Output pixel (x, y) of a viewport-sized texture is CSS (x / kx, y / ky).
            css_from_pos: row_f32([[f64::from(css.0) / f64::from(width), 0.0, 0.0], [0.0, f64::from(css.1) / f64::from(height), 0.0]]),
            uv_from_css: row_f32([[1.0 / f64::from(css.0), 0.0, 0.0], [0.0, 1.0 / f64::from(css.1), 0.0]]),
            clips: [empty_clip(), empty_clip()],
            misc: [1.0, 1.0, 0.0, 0.0],
        };
        if !compositor.draw(gpu, target, (width, height), &page.texture, &params) {
            return false;
        }
        let Some(output) = target.as_ref().map(|target| &target.texture) else {
            return false;
        };
        window.paint_surface(bounds, texture_source(output, width, height));
        true
    }

    /// Starts a compositor frame: textures and targets not used by the
    /// frame are released when it ends.
    pub fn begin_compositor_frame(&mut self) {
        self.compositor_used.clear();
    }

    pub fn end_compositor_frame(&mut self) {
        let used = &self.compositor_used;
        self.tile_targets.retain(|key, _| used.contains(key));
        self.uploads.retain(|key, _| used.contains(key));
    }

    /// A wgpu texture holding straight-alpha BGRA pixels (a CPU tile), made
    /// once per tile and kept while frames draw it. `None` without a window device.
    pub fn upload_tile(
        &mut self,
        key: u64,
        width: u32,
        height: u32,
        bgra: &[u8],
        window: &Window,
    ) -> Option<wgpu::Texture> {
        self.compositor_used.insert(key);
        if let Some(texture) = self.uploads.get(&key) {
            return Some(texture.clone());
        }
        let gpu = self.publish_device(window)?;
        let limit = gpu.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > limit || height > limit || bgra.len() != width as usize * height as usize * 4 {
            return None;
        }
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("aries compositor tile"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bgra,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(width * 4), rows_per_image: Some(height) },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.uploads.insert(key, texture.clone());
        Some(texture)
    }

    /// Draws one compositor quad from a straight-alpha texture: the part
    /// `src` (texture pixels) is placed on `rect` (layer content CSS px),
    /// which `transform` maps into viewport CSS px, faded by `opacity` and
    /// clipped to `clip` (viewport CSS px). `bounds` is where the viewport
    /// (`css` CSS px) is drawn. Any affine transform works.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_compositor_texture(
        &mut self,
        key: u64,
        texture: &wgpu::Texture,
        src: [f32; 4],
        rect: [f32; 4],
        transform: [f64; 6],
        opacity: f32,
        clip: Option<[f32; 4]>,
        bounds: Bounds<Pixels>,
        css: (f32, f32),
        window: &mut Window,
    ) -> bool {
        self.compositor_used.insert(key);
        let Some(gpu) = self.publish_device(window) else {
            return false;
        };
        let scale_x = f32::from(bounds.size.width) / css.0.max(1.0);
        let scale_y = f32::from(bounds.size.height) / css.1.max(1.0);
        let place = |r: [f32; 4]| {
            Bounds::new(
                point(bounds.origin.x + px(r[0] * scale_x), bounds.origin.y + px(r[1] * scale_y)),
                size(px(r[2] * scale_x), px(r[3] * scale_y)),
            )
        };
        // Bounding box of the transformed quad, in viewport CSS px.
        let [a, b, c, d, e, f] = transform;
        let corners = [
            (f64::from(rect[0]), f64::from(rect[1])),
            (f64::from(rect[0] + rect[2]), f64::from(rect[1])),
            (f64::from(rect[0]), f64::from(rect[1] + rect[3])),
            (f64::from(rect[0] + rect[2]), f64::from(rect[1] + rect[3])),
        ]
        .map(|(x, y)| (a * x + c * y + e, b * x + d * y + f));
        let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_x = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let max_y = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
            return false;
        }
        let mut visible = place([min_x as f32, min_y as f32, (max_x - min_x) as f32, (max_y - min_y) as f32])
            .intersect(&bounds);
        if let Some(clip) = clip {
            visible = visible.intersect(&place(clip));
        }
        if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
            return true;
        }
        let dpr = window.scale_factor();
        let origin_dev = (
            (f32::from(visible.origin.x) * dpr).floor(),
            (f32::from(visible.origin.y) * dpr).floor(),
        );
        let end_dev = (
            ((f32::from(visible.origin.x) + f32::from(visible.size.width)) * dpr).ceil(),
            ((f32::from(visible.origin.y) + f32::from(visible.size.height)) * dpr).ceil(),
        );
        let output_size = ((end_dev.0 - origin_dev.0).max(1.0) as u32, (end_dev.1 - origin_dev.1).max(1.0) as u32);
        let sx = f64::from(scale_x * dpr);
        let sy = f64::from(scale_y * dpr);
        let css_from_pos = [
            [1.0 / sx, 0.0, (f64::from(origin_dev.0) - f64::from(f32::from(bounds.origin.x) * dpr)) / sx],
            [0.0, 1.0 / sy, (f64::from(origin_dev.1) - f64::from(f32::from(bounds.origin.y) * dpr)) / sy],
        ];
        let Some(inverse) = invert(transform) else {
            return false;
        };
        let texture_size = texture.size();
        let (tw, th) = (f64::from(texture_size.width.max(1)), f64::from(texture_size.height.max(1)));
        let [rx, ry, rw, rh] = rect.map(f64::from);
        let [ux, uy, uw, uh] = src.map(f64::from);
        if rw <= 0.0 || rh <= 0.0 {
            return true;
        }
        // Content CSS -> texture uv.
        let content_to_uv = [
            [uw / (rw * tw), 0.0, (ux - rx * uw / rw) / tw],
            [0.0, uh / (rh * th), (uy - ry * uh / rh) / th],
        ];
        let params = Params {
            css_from_pos: row_f32(css_from_pos),
            uv_from_css: row_f32(compose(content_to_uv, inverse)),
            clips: [empty_clip(), empty_clip()],
            // The tile is straight alpha: premultiply in the pass.
            misc: [opacity.clamp(0.0, 1.0), 1.0, 0.0, 0.0],
        };
        let compositor = self.compositor.get_or_insert_with(|| Compositor::new(&gpu.device));
        let target = self.tile_targets.entry(key).or_default();
        if !compositor.draw(&gpu, target, output_size, texture, &params) {
            return false;
        }
        let Some(output) = target.as_ref().map(|target| &target.texture) else {
            return false;
        };
        let destination = Bounds::new(
            point(px(origin_dev.0 / dpr), px(origin_dev.1 / dpr)),
            size(px(output_size.0 as f32 / dpr), px(output_size.1 as f32 / dpr)),
        );
        window.with_content_mask(
            Some(ContentMask { bounds: visible, fade_out: Default::default() }),
            |window| window.paint_surface(destination, texture_source(output, output_size.0, output_size.1)),
        );
        true
    }

    /// Draw the overlay segments and layers of this frame over the base page
    /// image. `bounds` is where the base image was drawn (scroll prediction
    /// included); `css` is the viewport size in CSS px the layer rectangles are
    /// measured in.
    pub fn paint(&mut self, bounds: Bounds<Pixels>, css: (f32, f32), window: &mut Window) {
        let gpu = self.publish_device(window);
        if (self.layers.is_empty() && self.overlays.is_empty()) || css.0 <= 0. || css.1 <= 0. {
            return;
        }
        let segments = self.overlays.len();
        // Keep render targets only for layers that still exist.
        let alive: Vec<u32> = self.layers.iter().map(|layer| layer.id).collect();
        self.targets.retain(|key, _| *key == PAGE_KEY || alive.contains(key));
        for segment in 0..=segments {
            if segment > 0 {
                self.paint_overlay(segment - 1, bounds, window);
            }
            for index in 0..self.layers.len() {
                if self.layers[index].after_segment == segment {
                    self.paint_layer(index, bounds, css, gpu.as_ref(), window);
                }
            }
        }
    }

    fn paint_overlay(&mut self, index: usize, bounds: Bounds<Pixels>, window: &mut Window) {
        self.overlay_images.resize_with(self.overlays.len(), || None);
        let Some(segment) = self.overlays.get(index).cloned().flatten() else {
            return;
        };
        let current = self.overlay_images[index]
            .as_ref()
            .filter(|image| image.version == segment.version)
            .map(|image| image.image.clone());
        let (image, pixels): (Rc<BgraImage>, Option<&[u8]>) = match current {
            Some(image) => (image, None),
            None => {
                if let Some(old) = self.overlay_images[index].take() {
                    window.drop_bgra_image(&old.image);
                }
                match BgraImage::new(size(segment.width.into(), segment.height.into())) {
                    Ok(image) => {
                        let image = Rc::new(image);
                        self.overlay_images[index] =
                            Some(OverlayImage { version: segment.version, image: image.clone() });
                        (image, Some(segment.pixels.as_slice()))
                    }
                    Err(_) => return,
                }
            }
        };
        if let Err(error) = window.paint_bgra_image(bounds, &image, pixels) {
            eprintln!("Could not paint page overlay: {error:#}");
        }
    }

    fn paint_layer(
        &mut self,
        index: usize,
        bounds: Bounds<Pixels>,
        css: (f32, f32),
        gpu: Option<&aries_gpu_layer::SharedGpu>,
        window: &mut Window,
    ) {
        let layer = self.layers[index].clone();
        let acquired = layer.slot.acquire();
        if acquired.waiting {
            // The GPU is still writing the newest frame: come back soon.
            window.request_animation_frame();
        }
        let Some(frame) = acquired.frame else {
            return;
        };
        let scale_x = f32::from(bounds.size.width) / css.0;
        let scale_y = f32::from(bounds.size.height) / css.1;
        let place = |rect: [f32; 4]| {
            Bounds::new(
                point(bounds.origin.x + px(rect[0] * scale_x), bounds.origin.y + px(rect[1] * scale_y)),
                size(px(rect[2] * scale_x), px(rect[3] * scale_y)),
            )
        };
        let visible = place(layer.clip).intersect(&bounds);
        if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
            return;
        }
        if layer.is_simple() {
            // Scale and translate only: GPUI draws the texture as it is.
            let destination = place(layer.rect);
            window.with_content_mask(
                Some(ContentMask { bounds: visible, fade_out: Default::default() }),
                |window| {
                    window.paint_surface(destination, texture_source(frame.texture(), frame.width, frame.height))
                },
            );
            return;
        }
        let Some(gpu) = gpu else {
            return;
        };
        // Compositor pass: one texture covering the visible box in device
        // pixels, so pixels line up with the window grid.
        let dpr = window.scale_factor();
        let origin_dev = (
            (f32::from(visible.origin.x) * dpr).floor(),
            (f32::from(visible.origin.y) * dpr).floor(),
        );
        let end_dev = (
            ((f32::from(visible.origin.x) + f32::from(visible.size.width)) * dpr).ceil(),
            ((f32::from(visible.origin.y) + f32::from(visible.size.height)) * dpr).ceil(),
        );
        let output_size = ((end_dev.0 - origin_dev.0).max(1.0) as u32, (end_dev.1 - origin_dev.1).max(1.0) as u32);
        // Output pixel -> CSS px.
        let sx = f64::from(scale_x * dpr);
        let sy = f64::from(scale_y * dpr);
        let css_from_pos = [
            [1.0 / sx, 0.0, (f64::from(origin_dev.0) - f64::from(f32::from(bounds.origin.x) * dpr)) / sx],
            [0.0, 1.0 / sy, (f64::from(origin_dev.1) - f64::from(f32::from(bounds.origin.y) * dpr)) / sy],
        ];
        let Some(inverse) = invert(layer.transform) else {
            return;
        };
        let [lx, ly, lw, lh] = layer.local.map(f64::from);
        if lw <= 0.0 || lh <= 0.0 {
            return;
        }
        // CSS -> layer local -> uv.
        let local_to_uv = [[1.0 / lw, 0.0, -lx / lw], [0.0, 1.0 / lh, -ly / lh]];
        let uv_from_css = compose(local_to_uv, inverse);
        let mut clips = [empty_clip(), empty_clip()];
        for (slot, clip) in clips.iter_mut().zip(&layer.shape_clips) {
            *slot = clip_params(clip);
        }
        let params = Params {
            css_from_pos: row_f32(css_from_pos),
            uv_from_css: row_f32(uv_from_css),
            clips,
            misc: [layer.opacity, 0.0, layer.shape_clips.len() as f32, 0.0],
        };
        let compositor = self.compositor.get_or_insert_with(|| Compositor::new(&gpu.device));
        let target = self.targets.entry(layer.id).or_default();
        if !compositor.draw(gpu, target, output_size, frame.texture(), &params) {
            return;
        }
        let Some(output) = target.as_ref().map(|target| &target.texture) else {
            return;
        };
        let destination = Bounds::new(
            point(px(origin_dev.0 / dpr), px(origin_dev.1 / dpr)),
            size(px(output_size.0 as f32 / dpr), px(output_size.1 as f32 / dpr)),
        );
        window.with_content_mask(
            Some(ContentMask { bounds: visible, fade_out: Default::default() }),
            |window| window.paint_surface(destination, texture_source(output, output_size.0, output_size.1)),
        );
    }
}

fn empty_clip() -> ClipParams {
    ClipParams { inverse: [[0.0; 4]; 2], rect: [0.0; 4], radii_x: [0.0; 4], radii_y: [0.0; 4] }
}

fn texture_source(texture: &wgpu::Texture, width: u32, height: u32) -> SurfaceSource {
    // HDR video tiles are marked so the renderer passes their light through untouched.
    let texture: Arc<dyn std::any::Any + Send + Sync> = if is_hdr_tile(texture) {
        Arc::new(gpui_wgpu::HdrTile(texture.clone()))
    } else {
        Arc::new(texture.clone())
    };
    SurfaceSource::Texture {
        texture,
        size: size(DevicePixels(width as i32), DevicePixels(height as i32)),
    }
}

/// Inverse of a CSS matrix as shader rows.
fn invert(matrix: [f64; 6]) -> Option<[[f64; 3]; 2]> {
    let [a, b, c, d, e, f] = matrix;
    let determinant = a * d - b * c;
    if !determinant.is_finite() || determinant.abs() < 1e-12 {
        return None;
    }
    let inverse = [
        d / determinant,
        -b / determinant,
        -c / determinant,
        a / determinant,
        (c * f - d * e) / determinant,
        (b * e - a * f) / determinant,
    ];
    Some(rows(inverse))
}
