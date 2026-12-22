//! GPU layers: canvas pictures that go to the screen without a CPU copy.
//!
//! The page painter draws a GPU canvas (WebGL, WebGPU, later video) as a
//! transparent hole and leaves its pixels on the GPU. This crate holds what the
//! page side and the window side share:
//!
//! - `SharedGpu`: the window renderer's wgpu device and queue. The window
//!   publishes it once; WebGPU renders on it directly and WebGL allocates its
//!   dmabuf-backed buffers on it.
//! - `LayerSlot`: one slot per GPU canvas. The canvas publishes its newest
//!   finished frame, the window reads the newest ready frame at every display
//!   frame. A slot lives as long as its canvas.
//! - `DmabufImage`: a linear Vulkan image whose memory is a dmabuf, so one
//!   buffer is both a wgpu texture (window side) and an EGL image (WebGL side).
//!
//! Kill switch: `ARIES_GPU_LAYERS=0` turns every layer path off and keeps the
//! read-back path. `ARIES_GPU_LAYERS=1` forces the EGL dmabuf paths on; unset,
//! a start-up probe in a child process decides (see `probe`).

mod budget;
mod dmabuf;
pub mod hdr;
mod identity;
mod page_image;
pub mod probe;
mod slot;
mod video;

use std::sync::{Arc, Mutex, OnceLock};

pub use budget::{BudgetOwner, Evictor, MemoryBudget, Reservation, memory_budget};
pub use dmabuf::{DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, DmabufImage, vulkan_vendor_id};
pub use identity::{GpuIdentity, vulkan_identity};
pub use hdr::{DynamicRangeLimit, HdrInfo, RangeLimitHandle, ToneMap, ToneMapper, Transfer};
pub use page_image::GpuPageImage;
pub use video::{ColorMatrix, VideoPlane, VideoSurface};
pub use slot::{
    Acquired, LayerFrame, LayerImage, LayerPresent, LayerPresenter, LayerSlot, id_from_placeholder_pixel,
    lookup_slot, set_frame_waker,
};

/// Value of `ARIES_GPU_LAYERS`: `Some(false)` for `0`/`off`/`false`, `Some(true)` for `1`/`on`/`true`.
fn layers_flag() -> Option<bool> {
    static FLAG: OnceLock<Option<bool>> = OnceLock::new();
    *FLAG.get_or_init(read_layers_flag)
}

fn read_layers_flag() -> Option<bool> {
    match std::env::var("ARIES_GPU_LAYERS").as_deref() {
        Ok("0") | Ok("off") | Ok("false") => Some(false),
        Ok("1") | Ok("on") | Ok("true") => Some(true),
        _ => None,
    }
}

/// Device sharing is on unless `ARIES_GPU_LAYERS=0`. It covers the page image
/// rendered on the window's own device and WebGPU canvases. Neither uses EGL,
/// so neither can hit the driver abort described at [`interop_enabled`].
pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| layers_flag() != Some(false))
}

/// The EGL dmabuf paths (WebGL canvases and hardware video through EGL).
///
/// * `ARIES_GPU_LAYERS=1`: on. `ARIES_GPU_LAYERS=0`: off.
/// * Unset: on once the start-up probe ([`probe::start`]) has passed. Until
///   then, and when it fails, they are off and pages use the copy path.
///
/// Mesa's radeonsi aborts the whole process from its own submission thread
/// when the kernel rejects a command stream with -ENOMEM ("amdgpu: The CS has
/// been rejected (-12)", coredump of 2026-12-09 12:22). Nothing in this
/// process can catch that, which is why the check runs in a child process.
pub fn interop_enabled() -> bool {
    match layers_flag() {
        Some(forced) => forced,
        None => enabled() && probe::passed(),
    }
}

/// The window renderer's GPU device and queue.
#[derive(Clone)]
pub struct SharedGpu {
    pub device: Arc<wgpu::Device>,
    pub queue: Arc<wgpu::Queue>,
}

static SHARED: Mutex<Option<SharedGpu>> = Mutex::new(None);

/// Called by the window once it knows its device (and with `None` when the
/// device was lost). Canvases created later use it.
pub fn set_shared_gpu(gpu: Option<SharedGpu>) {
    if let Some(gpu) = &gpu {
        dmabuf::configure_budget(&gpu.device);
    }
    if let Ok(mut slot) = SHARED.lock() {
        *slot = gpu;
    }
}

/// The window's device, or `None` before the window opened, after device
/// loss, or when layers are turned off.
pub fn shared_gpu() -> Option<SharedGpu> {
    if !enabled() {
        return None;
    }
    SHARED.lock().ok().and_then(|slot| slot.clone())
}
