//! Aries: lets the app take raw touches before gpui's own gesture recognizer sees them.
//!
//! gpui turns raw touches into scroll, tap and long-press mouse events. A browser needs the raw
//! contacts instead (pan and fling on the compositor thread, pinch zoom, DOM touch events), so
//! the platform windows offer every touch to the claim function installed here first. A touch the
//! claim function takes never reaches gpui's recognizer; every other touch (window chrome,
//! popups) behaves as before.

use std::sync::{Arc, Mutex};

use gpui::{AnyWindowHandle, TouchEvent};

/// Returns true when the app takes this touch event. It is called on the platform thread, for
/// every phase of every touch, with the window the touch started in.
pub type Claim = dyn Fn(AnyWindowHandle, &TouchEvent) -> bool + Send + Sync;

static CLAIM: Mutex<Option<Arc<Claim>>> = Mutex::new(None);

/// Installs (or removes) the claim function.
pub fn set_claim(claim: Option<Arc<Claim>>) {
    *CLAIM.lock().unwrap_or_else(|e| e.into_inner()) = claim;
}

/// Offers a touch to the app. True means the app took it and the platform must not forward it.
pub fn offer(window: AnyWindowHandle, event: &TouchEvent) -> bool {
    let claim = CLAIM.lock().unwrap_or_else(|e| e.into_inner()).clone();
    claim.is_some_and(|claim| claim(window, event))
}
