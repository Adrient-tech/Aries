//! Event queue shared by capture and WebRTC.
//!
//! Background threads push JSON events (`done`, `icecandidate`, `dc-message`,
//! ...). The script thread drains them with [`drain_events`] and turns them
//! into promise settlements and DOM events.

use parking_lot::Mutex;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::OnceLock;

static EVENTS: Mutex<VecDeque<Value>> = Mutex::new(VecDeque::new());
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// The host registers a callback that schedules a drain on the script thread.
/// It may be called from any thread.
pub fn set_wake(wake: impl Fn() + Send + Sync + 'static) {
    let _ = WAKE.set(Box::new(wake));
}

pub fn push_event(event: Value) {
    EVENTS.lock().push_back(event);
    if let Some(wake) = WAKE.get() {
        wake();
    }
}

/// Removes up to `max` events, oldest first.
pub fn drain_events(max: usize) -> Vec<Value> {
    let mut events = EVENTS.lock();
    let take = events.len().min(max);
    events.drain(..take).collect()
}

pub fn has_pending_events() -> bool {
    !EVENTS.lock().is_empty()
}
