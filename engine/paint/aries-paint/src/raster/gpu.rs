//! GPU page raster through wgpu and Vello.
//!
//! One wgpu device is created on first use and shared by every raster call.
//! The target texture is resized in place, so a frame costs one GPU render and
//! one read-back, not a new device. When no GPU is available, or when
//! `ARIES_GPU_RASTER=0` is set, callers fall back to the CPU renderer.
//!
//! Second path (`raster_snapshot_to_gpu`): when the window renderer shares its
//! wgpu device (`aries_gpu_layer::shared_gpu`), Vello renders the page straight
//! into a texture on that device and the window draws the texture. The result
//! is never read back unless something needs CPU pixels (screenshots, CDP
//! capture, PDF), which keep calling the functions above.

use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use std::sync::Arc;

use anyrender::PaintScene;
use anyrender_vello::VelloScenePainter;
use aries_gpu_layer::GpuPageImage;
use aries_layout::PaintSnapshot;
use peniko::kurbo::{Affine, Rect};
use wgpu::TextureUsages;
use wgpu_context::{BufferRenderer, BufferRendererConfig, DeviceHandle};

struct GpuRaster {
    target: BufferRenderer,
    renderer: vello::Renderer,
    scene: vello::Scene,
    size: (u32, u32),
}

static GPU: OnceLock<Option<Mutex<GpuRaster>>> = OnceLock::new();
static FAILED: AtomicBool = AtomicBool::new(false);

fn enabled() -> bool {
    !matches!(
        std::env::var("ARIES_GPU_RASTER").as_deref(),
        Ok("0") | Ok("off") | Ok("false")
    )
}

/// Creates the standalone device used for read-back raster.
///
/// The instance is limited to the primary backends (Vulkan, Metal, DX12). The
/// default instance of `wgpu_context` also opens the GL backend, which
/// initialises an EGL display and a Mesa GL context on this thread. WebGL owns
/// its own EGL contexts in the same process; a second, unrelated GL stack
/// here is exactly the kind of cross-talk that aborts inside the driver.
/// A software adapter (llvmpipe, lavapipe) is refused: Vello CPU is faster.
fn create() -> Option<Mutex<GpuRaster>> {
    if !enabled() {
        return None;
    }
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::PRIMARY;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .map_err(|error| eprintln!("Aries: no GPU for page raster, using CPU ({error:?})"))
    .ok()?;
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu {
        eprintln!("Aries: GPU for page raster is a software renderer ({}), using CPU", info.name);
        return None;
    }
    let limits = wgpu::Limits {
        max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
        ..wgpu::Limits::default()
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("aries page raster"),
        required_features: wgpu::Features::empty(),
        required_limits: limits,
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        trace: wgpu::Trace::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
    }))
    .map_err(|error| eprintln!("Aries: GPU raster device failed, using CPU ({error:?})"))
    .ok()?;
    // A device error (validation failure) or a lost device must not abort the
    // browser: log it and send the next frames to the CPU renderer.
    device.on_uncaptured_error(Arc::new(|error: wgpu::Error| {
        eprintln!("Aries: GPU raster device error, switching to CPU ({error})");
        FAILED.store(true, Ordering::Relaxed);
    }));
    device.set_device_lost_callback(|reason, message| {
        eprintln!("Aries: GPU raster device lost ({reason:?}: {message}), switching to CPU");
        FAILED.store(true, Ordering::Relaxed);
    });
    let target = BufferRenderer::new(
        BufferRendererConfig { width: 1, height: 1, usage: TextureUsages::STORAGE_BINDING },
        DeviceHandle { instance, adapter, device, queue },
        0,
    );
    let renderer = vello::Renderer::new(
        target.device(),
        vello::RendererOptions {
            use_cpu: false,
            num_init_threads: std::num::NonZeroUsize::new(1),
            antialiasing_support: vello::AaSupport::area_only(),
            pipeline_cache: None,
        },
    )
    .map_err(|error| eprintln!("Aries: GPU raster setup failed, using CPU ({error})"))
    .ok()?;
    eprintln!("Aries: page raster on GPU: {} ({:?})", info.name, info.backend);
    Some(Mutex::new(GpuRaster {
        target,
        renderer,
        scene: vello::Scene::new(),
        size: (1, 1),
    }))
}

/// True when a GPU device exists and can hold a `width` x `height` target.
pub(super) fn available(width: u32, height: u32) -> bool {
    if FAILED.load(Ordering::Relaxed) {
        return false;
    }
    let Some(gpu) = GPU.get_or_init(create) else {
        return false;
    };
    let Ok(gpu) = gpu.lock() else {
        return false;
    };
    let limit = gpu.target.device().limits().max_texture_dimension_2d;
    width > 0 && height > 0 && width <= limit && height <= limit
}

/// Renders `draw` into `pixels` as RGBA8 with straight alpha. Call only after
/// [`available`] returned true. Returns false if the GPU failed this frame.
pub(super) fn render(
    width: u32,
    height: u32,
    pixels: &mut [u8],
    draw: impl FnOnce(&mut VelloScenePainter<'_, '_>),
) -> bool {
    let Some(Some(gpu)) = GPU.get() else {
        return false;
    };
    let Ok(mut gpu) = gpu.lock() else {
        return false;
    };
    let byte_len = width as usize * height as usize * 4;
    if pixels.len() < byte_len {
        return false;
    }
    if gpu.size != (width, height) {
        gpu.target.resize(width, height);
        gpu.size = (width, height);
    }
    let GpuRaster {
        target,
        renderer,
        scene,
        ..
    } = &mut *gpu;
    scene.reset();
    draw(&mut VelloScenePainter::new(scene));
    let view = target.target_texture_view();
    let result = renderer.render_to_texture(
        target.device(),
        target.queue(),
        scene,
        &view,
        &vello::RenderParams {
            base_color: vello::peniko::Color::TRANSPARENT,
            width,
            height,
            antialiasing_method: vello::AaConfig::Area,
        },
    );
    scene.reset();
    if let Err(error) = result {
        eprintln!("Aries: GPU raster failed, switching to CPU ({error})");
        FAILED.store(true, Ordering::Relaxed);
        return false;
    }
    target.copy_texture_to_buffer(&mut pixels[..byte_len]);
    true
}

// --- page image on the window's device ----------------------------------------

/// One pooled raster target. A target is free again once every
/// `GpuPageImage` that holds its lease is dropped (the window, or a compositor
/// tile cache).
struct SharedTarget {
    texture: wgpu::Texture,
    lease: Arc<()>,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    /// Value of `SharedRaster::tick` when the target was last handed out.
    last_used: u64,
    /// Budget bytes of the texture; returned when the target is dropped.
    _reservation: aries_gpu_layer::Reservation,
}

/// Pixel format of every pooled target.
const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// A free target of another size than the one asked for is dropped after this
/// many raster calls without use.
const IDLE_TICKS: u64 = 256;

impl SharedTarget {
    fn is_free(&self) -> bool {
        Arc::strong_count(&self.lease) == 1
    }
}

/// Drops free targets, least recently used first, until `wanted` bytes are
/// freed or none is left. Returns the bytes freed.
fn evict_free(pool: &mut Vec<SharedTarget>, wanted: u64) -> u64 {
    let mut freed = 0u64;
    while freed < wanted {
        let victim = pool
            .iter()
            .enumerate()
            .filter(|(_, target)| target.is_free())
            .min_by_key(|(_, target)| target.last_used)
            .map(|(index, _)| index);
        let Some(index) = victim else {
            break;
        };
        freed += pool.swap_remove(index)._reservation.bytes();
    }
    freed
}

/// Registers, once, what the pool frees when the GPU memory budget is short:
/// free textures, least recently used first. Uses `try_lock` because the
/// caller may be the raster itself, already holding the lock (the raster
/// evicts for itself in `render_in_scopes`).
fn register_evictor() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        aries_gpu_layer::memory_budget().set_evictor(
            aries_gpu_layer::BudgetOwner::PageRaster,
            Arc::new(|wanted| {
                let Ok(mut shared) = SHARED.try_lock() else {
                    return 0;
                };
                shared.as_mut().map_or(0, |shared| evict_free(&mut shared.pool, wanted))
            }),
        );
    });
}

struct SharedRaster {
    /// The device this renderer was built for; a new window device (after a
    /// device loss) needs a new renderer.
    device: Arc<wgpu::Device>,
    renderer: vello::Renderer,
    scene: vello::Scene,
    /// Textures, reused by size and format. Bounded by the GPU memory budget,
    /// not by a count.
    pool: Vec<SharedTarget>,
    /// Counts raster calls; orders targets by recency.
    tick: u64,
}

static SHARED: Mutex<Option<SharedRaster>> = Mutex::new(None);
/// Address of the window device the shared path gave up on, or 0. A different
/// device (after a device loss) starts with a clean slate.
static SHARED_FAILED_ON: AtomicUsize = AtomicUsize::new(0);

fn device_key(device: &Arc<wgpu::Device>) -> usize {
    Arc::as_ptr(device) as usize
}

fn shared_failed_for(device: &Arc<wgpu::Device>) -> bool {
    SHARED_FAILED_ON.load(Ordering::Relaxed) == device_key(device)
}

fn fail_shared(device: &Arc<wgpu::Device>) {
    SHARED_FAILED_ON.store(device_key(device), Ordering::Relaxed);
}

/// A rectangle of the snapshot surface, in device pixels, measured from the
/// top-left corner of the surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuRasterRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// What the shared GPU raster path is doing right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuRasterStatus {
    /// `ARIES_GPU_RASTER=0` or `ARIES_GPU_LAYERS=0`.
    Disabled,
    /// The window has not published its device yet (or lost it).
    NoSharedDevice,
    Active,
    /// A GPU error turned the path off for the current window device. Frames
    /// use the CPU renderer until the device changes or the browser restarts.
    Failed,
}

pub fn gpu_raster_status() -> GpuRasterStatus {
    if !enabled() || !aries_gpu_layer::enabled() {
        return GpuRasterStatus::Disabled;
    }
    match aries_gpu_layer::shared_gpu() {
        None => GpuRasterStatus::NoSharedDevice,
        Some(gpu) if shared_failed_for(&gpu.device) => GpuRasterStatus::Failed,
        Some(_) => GpuRasterStatus::Active,
    }
}

/// Renders `snapshot` into a texture on the window's device. Returns
/// `Ok(None)` when that is not possible (no shared device, GPU raster off, a
/// filter in the snapshot, GPU memory budget full, GPU error); the caller then uses
/// the read-back path, which is always correct.
pub fn raster_snapshot_to_gpu(
    snapshot: &PaintSnapshot,
) -> Result<Option<GpuPageImage>, crate::PaintError> {
    let (layout, filter_depth) = super::validated_snapshot_layout(snapshot)?;
    // Filters run on the CPU renderer only.
    if filter_depth != 0 {
        return Ok(None);
    }
    let region = GpuRasterRegion { x: 0, y: 0, width: layout.width, height: layout.height };
    render_shared(snapshot, layout, region)
}

/// Like [`raster_snapshot_to_gpu`] for one rectangle of the surface (a tile or
/// a layer). The texture has the size of the region; fragments outside it are
/// not painted. A region that is empty or reaches outside the surface gives
/// `Ok(None)`.
pub fn raster_snapshot_region_to_gpu(
    snapshot: &PaintSnapshot,
    region: GpuRasterRegion,
) -> Result<Option<GpuPageImage>, crate::PaintError> {
    let (layout, filter_depth) = super::validated_snapshot_layout(snapshot)?;
    if filter_depth != 0 {
        return Ok(None);
    }
    let inside = region.width > 0
        && region.height > 0
        && u64::from(region.x) + u64::from(region.width) <= u64::from(layout.width)
        && u64::from(region.y) + u64::from(region.height) <= u64::from(layout.height);
    if !inside {
        return Ok(None);
    }
    render_shared(snapshot, layout, region)
}

fn render_shared(
    snapshot: &PaintSnapshot,
    layout: super::RasterBufferLayout,
    region: GpuRasterRegion,
) -> Result<Option<GpuPageImage>, crate::PaintError> {
    if !enabled() {
        return Ok(None);
    }
    let Some(gpu) = aries_gpu_layer::shared_gpu() else {
        // The window has no device (closed, lost, or layers off): free what
        // was built on the old one.
        if let Ok(mut shared) = SHARED.lock() {
            shared.take();
        }
        return Ok(None);
    };
    if shared_failed_for(&gpu.device) {
        return Ok(None);
    }
    let limit = gpu.device.limits().max_texture_dimension_2d;
    if region.width > limit || region.height > limit {
        return Ok(None);
    }
    let Ok(mut guard) = SHARED.lock() else {
        return Ok(None);
    };
    // The window owns this device and its error handler. Catch errors from
    // our calls in scopes (per thread, so they cover exactly this call) and
    // turn a failure into "path off" instead of an abort. Scopes are a stack:
    // the memory scope was pushed last and is popped first, and both are
    // always popped.
    let validation_scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let memory_scope = gpu.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let result = render_in_scopes(&mut guard, &gpu, snapshot, layout, region);
    let memory_error = pollster::block_on(memory_scope.pop());
    let validation_error = pollster::block_on(validation_scope.pop());
    if let Some(error) = memory_error.or(validation_error) {
        eprintln!("Aries: GPU raster device error, switching to read-back ({error})");
        fail_shared(&gpu.device);
        return Ok(None);
    }
    result
}

fn render_in_scopes(
    guard: &mut Option<SharedRaster>,
    gpu: &aries_gpu_layer::SharedGpu,
    snapshot: &PaintSnapshot,
    layout: super::RasterBufferLayout,
    region: GpuRasterRegion,
) -> Result<Option<GpuPageImage>, crate::PaintError> {
    if guard.as_ref().is_none_or(|shared| !Arc::ptr_eq(&shared.device, &gpu.device)) {
        // A new window device: nothing built on the old one may be reused.
        guard.take();
        register_evictor();
        let renderer = vello::Renderer::new(
            &gpu.device,
            vello::RendererOptions {
                use_cpu: false,
                num_init_threads: std::num::NonZeroUsize::new(1),
                antialiasing_support: vello::AaSupport::area_only(),
                pipeline_cache: None,
            },
        );
        match renderer {
            Ok(renderer) => {
                *guard = Some(SharedRaster {
                    device: gpu.device.clone(),
                    renderer,
                    scene: vello::Scene::new(),
                    pool: Vec::new(),
                    tick: 0,
                });
            }
            Err(error) => {
                eprintln!("Aries: GPU raster on the window device failed, reading back ({error})");
                fail_shared(&gpu.device);
                return Ok(None);
            }
        }
    }
    let Some(shared) = guard.as_mut() else {
        return Ok(None);
    };
    let size = (region.width, region.height);
    shared.tick += 1;
    let tick = shared.tick;
    // Drop free targets of other sizes that have been idle for a while.
    shared.pool.retain(|target| {
        !target.is_free() || target.size == size || tick - target.last_used <= IDLE_TICKS
    });
    // Reuse a free texture of this size and format (least recently used first,
    // so the pool wears evenly); otherwise make one.
    let reuse = shared
        .pool
        .iter()
        .enumerate()
        .filter(|(_, target)| target.is_free() && target.size == size && target.format == TARGET_FORMAT)
        .min_by_key(|(_, target)| target.last_used)
        .map(|(index, _)| index);
    let index = match reuse {
        Some(index) => index,
        None => {
            // Reserve first. When the budget is short, evict our own least
            // recently used free textures one at a time and retry; when none
            // is left the request is refused and the caller paints on the CPU
            // instead of risking an out-of-memory abort in the driver.
            let bytes = u64::from(size.0) * u64::from(size.1) * 4;
            let reservation = loop {
                if let Some(reservation) = aries_gpu_layer::memory_budget()
                    .try_reserve(aries_gpu_layer::BudgetOwner::PageRaster, bytes)
                {
                    break reservation;
                }
                if evict_free(&mut shared.pool, 1) == 0 {
                    return Ok(None);
                }
            };
            // Vello writes the texture as a storage image; the window samples it.
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("aries page image"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TARGET_FORMAT,
                usage: TextureUsages::STORAGE_BINDING | TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            shared.pool.push(SharedTarget {
                texture,
                lease: Arc::new(()),
                size,
                format: TARGET_FORMAT,
                last_used: tick,
                _reservation: reservation,
            });
            shared.pool.len() - 1
        }
    };
    shared.pool[index].last_used = tick;
    let SharedRaster { renderer, scene, pool, .. } = &mut *shared;
    let target = &pool[index];
    scene.reset();
    let painted = paint_region(scene, snapshot, layout, region);
    if let Err(error) = painted {
        scene.reset();
        return Err(error);
    }
    let view = target.texture.create_view(&wgpu::TextureViewDescriptor::default());
    let rendered = renderer.render_to_texture(
        &gpu.device,
        &gpu.queue,
        scene,
        &view,
        &vello::RenderParams {
            base_color: vello::peniko::Color::TRANSPARENT,
            width: size.0,
            height: size.1,
            antialiasing_method: vello::AaConfig::Area,
        },
    );
    scene.reset();
    if let Err(error) = rendered {
        eprintln!("Aries: GPU raster failed, switching to read-back ({error})");
        fail_shared(&gpu.device);
        return Ok(None);
    }
    Ok(Some(GpuPageImage {
        texture: target.texture.clone(),
        width: size.0,
        height: size.1,
        opaque: snapshot.canvas_color.alpha >= 1.0,
        lease: target.lease.clone(),
    }))
}

/// Paints the part of `snapshot` inside `region` into `scene`, with the
/// region's top-left corner at the scene origin.
fn paint_region(
    scene: &mut vello::Scene,
    snapshot: &PaintSnapshot,
    layout: super::RasterBufferLayout,
    region: GpuRasterRegion,
) -> Result<(), crate::PaintError> {
    let mut painter = VelloScenePainter::new(scene);
    let mut resources = super::RasterPaintResources::for_raster(layout.byte_len);
    if region.x == 0 && region.y == 0 && region.width == layout.width && region.height == layout.height {
        return super::paint_snapshot_contents(&mut painter, snapshot, layout.bounds(), &mut resources);
    }
    let mut recording = anyrender::Scene::new();
    super::paint_fragment_stream(
        &mut recording,
        snapshot,
        &snapshot.fragments,
        f64::from(snapshot.surface.device_scale),
        Rect::new(
            f64::from(region.x),
            f64::from(region.y),
            f64::from(region.x + region.width),
            f64::from(region.y + region.height),
        ),
        &mut resources,
    )?;
    super::paint_canvas(
        &mut painter,
        snapshot.canvas_color,
        Rect::new(0.0, 0.0, f64::from(region.width), f64::from(region.height)),
    );
    painter.append_scene(recording, Affine::translate((-f64::from(region.x), -f64::from(region.y))));
    Ok(())
}
