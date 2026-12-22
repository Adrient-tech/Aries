//! Aries: process-wide HDR output state, published by the platform windows and read by the app.
//!
//! The Wayland window publishes after it decided what the display and the swapchain are. The
//! app reads [`current`] (or waits for [`generation`] to change) and forwards it to the page
//! (`set_display_hdr`), which answers `(dynamic-range: high)` and picks the video output.

use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

/// What the output path can show right now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrState {
    /// The compositor reports the display the window is on as being in HDR mode.
    pub display_hdr: bool,
    /// The window presents an HDR format (scRGB FP16 or PQ 10-bit) with an HDR image description.
    pub swapchain_hdr: bool,
    /// Peak luminance over SDR reference white (1.0 = no headroom).
    pub headroom: f32,
}

impl HdrState {
    pub const SDR: HdrState = HdrState {
        display_hdr: false,
        swapchain_hdr: false,
        headroom: 1.0,
    };
}

static STATE: Mutex<HdrState> = Mutex::new(HdrState::SDR);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The latest published state.
pub fn current() -> HdrState {
    *STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Increases every time the published state changes.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Publishes a new state; does nothing when it equals the current one.
pub fn publish(state: HdrState) {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if *guard != state {
        *guard = state;
        GENERATION.fetch_add(1, Ordering::Release);
    }
}
