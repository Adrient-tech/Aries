//! The request channel between pages and the browser window for the
//! Fullscreen API. The page marks its element fullscreen itself (DOM state,
//! `:fullscreen`, top layer); the window hides its tabs and toolbar and fills
//! the screen. Esc, F11 or leaving fullscreen from the window manager comes
//! back as `notify_exited`, which makes the page run "exit fullscreen".

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// What the page asks the window to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullscreenRequest {
    /// Hide the browser chrome and fill the screen for page `owner`.
    Enter { request_id: u64, owner: u64 },
    /// Return the window to its normal state.
    Exit { owner: u64 },
}

/// Implemented once by the browser window.
pub trait FullscreenHost: Send + Sync {
    fn request(&self, request: FullscreenRequest);
}

#[derive(Clone, Debug)]
pub(super) enum PageEvent {
    Entered { request_id: u64 },
    Failed { request_id: u64, message: String },
    /// The window left fullscreen (Esc, F11, window manager).
    Exited,
}

#[derive(Default)]
struct State {
    host: Option<Arc<dyn FullscreenHost>>,
    queues: HashMap<u64, VecDeque<PageEvent>>,
    requests: HashMap<u64, u64>,
    /// The page that owns the fullscreen window.
    active: Option<u64>,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(|| Mutex::new(State::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static NEXT: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Installs the window that goes fullscreen. Without a host,
/// `document.fullscreenEnabled` is false and requests reject.
pub fn set_host(host: Arc<dyn FullscreenHost>) {
    state().host = Some(host);
}

/// The window finished an `Enter` request.
pub fn complete(request_id: u64, result: Result<(), String>) {
    let mut state = state();
    let Some(owner) = state.requests.remove(&request_id) else {
        return;
    };
    let event = match result {
        Ok(()) => {
            state.active = Some(owner);
            PageEvent::Entered { request_id }
        }
        Err(message) => PageEvent::Failed { request_id, message },
    };
    state.queues.entry(owner).or_default().push_back(event);
}

/// The window left fullscreen on its own (Esc, F11, window manager): the
/// page that owns it fully exits fullscreen.
pub fn notify_exited() {
    let mut state = state();
    if let Some(owner) = state.active.take() {
        state.queues.entry(owner).or_default().push_back(PageEvent::Exited);
    }
}

/// Whether a page currently owns the fullscreen window (the shell hides its
/// tabs and toolbar while this is true).
pub fn is_active() -> bool {
    state().active.is_some()
}

pub(super) fn open_owner() -> u64 {
    let id = next_id();
    state().queues.insert(id, VecDeque::new());
    id
}

pub(super) fn close_owner(owner: u64) {
    let host = {
        let mut state = state();
        state.queues.remove(&owner);
        state.requests.retain(|_, o| *o != owner);
        if state.active == Some(owner) {
            state.active = None;
            state.host.clone()
        } else {
            None
        }
    };
    if let Some(host) = host {
        host.request(FullscreenRequest::Exit { owner });
    }
}

pub(super) fn host_available() -> bool {
    state().host.is_some()
}

pub(super) fn enter(owner: u64) -> Option<u64> {
    let (host, request_id, already) = {
        let mut state = state();
        let host = state.host.clone()?;
        let request_id = next_id();
        let already = state.active == Some(owner);
        state.requests.insert(request_id, owner);
        (host, request_id, already)
    };
    if already {
        // The window is already fullscreen for this page (a nested element).
        complete(request_id, Ok(()));
    } else {
        host.request(FullscreenRequest::Enter { request_id, owner });
    }
    Some(request_id)
}

pub(super) fn exit(owner: u64) {
    let host = {
        let mut state = state();
        if state.active != Some(owner) {
            return;
        }
        state.active = None;
        state.host.clone()
    };
    if let Some(host) = host {
        host.request(FullscreenRequest::Exit { owner });
    }
}

pub(super) fn take_events(owner: u64) -> Vec<PageEvent> {
    state()
        .queues
        .get_mut(&owner)
        .map(|queue| queue.drain(..).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Recorder(Mutex<Vec<FullscreenRequest>>);
    impl FullscreenHost for Recorder {
        fn request(&self, request: FullscreenRequest) {
            self.0.lock().unwrap().push(request);
        }
    }

    #[test]
    fn enter_exit_and_escape_reach_the_page() {
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        set_host(recorder.clone());
        let owner = open_owner();
        let request = enter(owner).expect("host");
        complete(request, Ok(()));
        assert!(is_active());
        assert!(matches!(take_events(owner)[0], PageEvent::Entered { .. }));
        notify_exited();
        assert!(!is_active());
        assert!(matches!(take_events(owner)[0], PageEvent::Exited));
        close_owner(owner);
    }
}
