//! The request channel between pages and the window that shows the floating
//! mini player (W15). The renderer never opens a window itself.
//!
//! Page -> host: `PipRequest` through the installed `PipHost`.
//! Host -> page: `complete()`, `notify_closed()` and `notify_resized()`; the
//! page's script picks them up with its `poll` call.
//!
//! The host needs the video's pictures. A request carries `owner` (the page's
//! channel id) and `element` (a token the page script gave the `<video>`), so
//! the host can ask that page's media pipeline for frames. That frame feed is
//! part of W15 and is not defined here.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// What the page asks the host to do.
#[derive(Clone, Debug)]
pub enum PipRequest {
    /// Open the mini player for a `<video>`.
    Enter {
        request_id: u64,
        owner: u64,
        element: u64,
        title: String,
        /// Natural size of the video, a hint for the first window size.
        width: u32,
        height: u32,
    },
    /// Close the mini player of `window_id` (`document.exitPictureInPicture()`).
    Exit { owner: u64, window_id: u64 },
}

/// Implemented once by the browser window (W15).
pub trait PipHost: Send + Sync {
    fn request(&self, request: PipRequest);
}

/// Why the host refused.
#[derive(Clone, Debug)]
pub struct PipError {
    /// A DOMException name, usually "NotAllowedError" or "NotSupportedError".
    pub name: &'static str,
    pub message: String,
}

#[derive(Clone, Debug)]
pub(super) enum PageEvent {
    Entered { request_id: u64, window_id: u64, width: u32, height: u32 },
    Failed { request_id: u64, name: &'static str, message: String },
    Left { window_id: u64 },
    Resized { window_id: u64, width: u32, height: u32 },
}

#[derive(Default)]
struct State {
    host: Option<Arc<dyn PipHost>>,
    queues: HashMap<u64, VecDeque<PageEvent>>,
    /// request id -> owner
    requests: HashMap<u64, u64>,
    /// window id -> owner
    windows: HashMap<u64, u64>,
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

/// Installs the host that shows mini players. Call once at window start-up.
/// Until then `document.pictureInPictureEnabled` is false and requests reject
/// with `NotSupportedError`.
pub fn set_host(host: Arc<dyn PipHost>) {
    state().host = Some(host);
}

/// The host finished a request: the mini player is open (`Ok(window_id, w, h)`)
/// or it refused. `window_id` is chosen by the host and must be unique.
pub fn complete(request_id: u64, result: Result<(u64, u32, u32), PipError>) {
    let mut state = state();
    let Some(owner) = state.requests.remove(&request_id) else {
        return;
    };
    let event = match result {
        Ok((window_id, width, height)) => {
            state.windows.insert(window_id, owner);
            PageEvent::Entered { request_id, window_id, width, height }
        }
        Err(error) => PageEvent::Failed { request_id, name: error.name, message: error.message },
    };
    state.queues.entry(owner).or_default().push_back(event);
}

/// The user closed the mini player (or the host did): the page gets
/// `leavepictureinpicture`.
pub fn notify_closed(window_id: u64) {
    let mut state = state();
    if let Some(owner) = state.windows.remove(&window_id) {
        state.queues.entry(owner).or_default().push_back(PageEvent::Left { window_id });
    }
}

/// The mini player was resized: the page's `PictureInPictureWindow` gets `resize`.
pub fn notify_resized(window_id: u64, width: u32, height: u32) {
    let mut state = state();
    if let Some(owner) = state.windows.get(&window_id).copied() {
        state
            .queues
            .entry(owner)
            .or_default()
            .push_back(PageEvent::Resized { window_id, width, height });
    }
}

/// The mini player of this engine process: the page's own `<video>` floats
/// over its page (the page script pins it, see `picture_in_picture.js`), so
/// the host only hands out window ids and reports the close. The window's
/// media strip (mini player bar) finds a floating video by its probe.
struct InPageHost;

impl PipHost for InPageHost {
    fn request(&self, request: PipRequest) {
        match request {
            PipRequest::Enter { request_id, width, height, .. } => {
                let window_id = next_id();
                let (width, height) = if width == 0 || height == 0 {
                    (320, 180)
                } else {
                    (320, ((320.0 * f64::from(height) / f64::from(width)).round() as u32).clamp(90, 640))
                };
                complete(request_id, Ok((window_id, width, height)));
            }
            PipRequest::Exit { window_id, .. } => notify_closed(window_id),
        }
    }
}

/// Installs the in-page mini player host unless another host is set.
pub fn install_in_page_host() {
    let mut state = state();
    if state.host.is_none() {
        state.host = Some(Arc::new(InPageHost));
    }
}

// ---- used by the page script (native.rs)

pub(super) fn open_owner() -> u64 {
    let id = next_id();
    state().queues.insert(id, VecDeque::new());
    id
}

/// Page closed: forget it, and close its mini players.
pub(super) fn close_owner(owner: u64) {
    let (host, windows) = {
        let mut state = state();
        state.queues.remove(&owner);
        state.requests.retain(|_, o| *o != owner);
        let windows: Vec<u64> = state
            .windows
            .iter()
            .filter(|(_, o)| **o == owner)
            .map(|(window, _)| *window)
            .collect();
        for window in &windows {
            state.windows.remove(window);
        }
        (state.host.clone(), windows)
    };
    if let Some(host) = host {
        for window_id in windows {
            host.request(PipRequest::Exit { owner, window_id });
        }
    }
}

pub(super) fn host_available() -> bool {
    state().host.is_some()
}

/// Sends an `Enter` request; returns its id, or `None` when no host exists.
pub(super) fn enter(owner: u64, element: u64, title: String, width: u32, height: u32) -> Option<u64> {
    let (host, request_id) = {
        let mut state = state();
        let host = state.host.clone()?;
        let request_id = next_id();
        state.requests.insert(request_id, owner);
        (host, request_id)
    };
    host.request(PipRequest::Enter { request_id, owner, element, title, width, height });
    Some(request_id)
}

pub(super) fn exit(owner: u64, window_id: u64) {
    let host = state().host.clone();
    if let Some(host) = host {
        host.request(PipRequest::Exit { owner, window_id });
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

    struct Recorder(Mutex<Vec<PipRequest>>);
    impl PipHost for Recorder {
        fn request(&self, request: PipRequest) {
            self.0.lock().unwrap().push(request);
        }
    }

    #[test]
    fn routes_host_answers_to_the_asking_page() {
        let recorder = Arc::new(Recorder(Mutex::new(Vec::new())));
        set_host(recorder.clone());
        let owner = open_owner();
        let request = enter(owner, 7, "clip".into(), 640, 360).expect("host installed");
        assert!(matches!(recorder.0.lock().unwrap()[0], PipRequest::Enter { element: 7, .. }));
        complete(request, Ok((9001, 320, 180)));
        let events = take_events(owner);
        assert!(matches!(events[0], PageEvent::Entered { window_id: 9001, width: 320, .. }));
        notify_resized(9001, 400, 225);
        notify_closed(9001);
        let events = take_events(owner);
        assert!(matches!(events[0], PageEvent::Resized { width: 400, .. }));
        assert!(matches!(events[1], PageEvent::Left { window_id: 9001 }));
        close_owner(owner);
    }
}
