//! The window side of touch input for the page viewport.
//!
//! The Wayland (`wl_touch`) and X11 (XInput2 touch) backends of the vendored GPUI platform offer
//! every raw touch to [`claim`] before GPUI's own gesture recognizer sees it. A touch that starts
//! inside the bounds of a page viewport belongs to that viewport for its whole life: it never
//! becomes a GPUI scroll or click. The viewport (`surface.rs`) receives the raw contacts through
//! a channel and turns them into
//!
//! * pan, fling and overscroll on the compositor (`InputEvent::Touch`),
//! * pinch zoom of the page (two contacts),
//! * `touchstart`/`touchmove`/`touchend` and the matching pointer events in the page,
//! * a compatibility click when the contact was a tap, and a context menu after a long press.
//!
//! Anything that starts outside every viewport (tabs, toolbar, popups) is not claimed and keeps
//! working through GPUI.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use gpui::{AnyWindowHandle, Bounds, Pixels, Point, TouchEvent, TouchId};
use tokio::sync::mpsc;

/// A contact that moved less than this many CSS px is still a tap.
pub(super) const TAP_SLOP: f64 = 10.0;
/// A contact held this long without moving opens the context menu.
pub(super) const LONG_PRESS: Duration = Duration::from_millis(500);
/// Velocity is measured over this much of the end of a pan.
const VELOCITY_WINDOW: Duration = Duration::from_millis(100);
/// Page zoom limits of pinch zoom.
pub(super) const MIN_ZOOM: f64 = 0.25;
pub(super) const MAX_ZOOM: f64 = 5.0;

/// Where a viewport sits, shared with the platform thread.
pub(super) struct TouchRegion {
    state: Mutex<RegionState>,
}

struct RegionState {
    window: AnyWindowHandle,
    /// Window-space bounds of the viewport; `None` until it was painted.
    bounds: Option<Bounds<Pixels>>,
    /// The viewport takes touches only while its tab is shown.
    enabled: bool,
    claimed: HashSet<TouchId>,
    sender: mpsc::UnboundedSender<TouchEvent>,
}

static REGIONS: Mutex<Vec<Weak<TouchRegion>>> = Mutex::new(Vec::new());
static INSTALL: OnceLock<()> = OnceLock::new();

impl TouchRegion {
    pub(super) fn new(window: AnyWindowHandle) -> (Arc<Self>, mpsc::UnboundedReceiver<TouchEvent>) {
        INSTALL.get_or_init(|| gpui_wgpu::touch_tap::set_claim(Some(Arc::new(claim))));
        let (sender, receiver) = mpsc::unbounded_channel();
        let region = Arc::new(Self {
            state: Mutex::new(RegionState {
                window,
                bounds: None,
                enabled: true,
                claimed: HashSet::new(),
                sender,
            }),
        });
        let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
        regions.retain(|region| region.strong_count() > 0);
        regions.push(Arc::downgrade(&region));
        (region, receiver)
    }

    pub(super) fn set_bounds(&self, bounds: Bounds<Pixels>) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).bounds = Some(bounds);
    }

    pub(super) fn set_enabled(&self, enabled: bool) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.enabled = enabled;
        if !enabled {
            state.claimed.clear();
        }
    }
}

/// The claim function installed in `gpui_wgpu::touch_tap`, called on the platform thread.
fn claim(window: AnyWindowHandle, event: &TouchEvent) -> bool {
    let regions: Vec<Arc<TouchRegion>> = REGIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for region in regions {
        let mut state = region.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.window != window {
            continue;
        }
        match event.phase {
            gpui::TouchPhase::Started => {
                let inside = state.enabled && state.bounds.is_some_and(|bounds| bounds.contains(&event.position));
                if inside {
                    state.claimed.insert(event.id);
                    let _ = state.sender.send(event.clone());
                    return true;
                }
            }
            phase => {
                if state.claimed.contains(&event.id) {
                    if matches!(phase, gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled) {
                        state.claimed.remove(&event.id);
                    }
                    let _ = state.sender.send(event.clone());
                    return true;
                }
            }
        }
    }
    false
}

/// One contact the viewport tracks.
pub(super) struct Finger {
    pub id: TouchId,
    /// Identifier the page sees (`Touch.identifier`).
    pub page_id: i32,
    pub start: Point<Pixels>,
    pub last: Point<Pixels>,
    pub started: Instant,
    /// Position history for the velocity of a fling, newest last.
    samples: VecDeque<(Instant, Point<Pixels>)>,
    /// The contact left the tap slop.
    pub moved: bool,
}

impl Finger {
    fn new(id: TouchId, page_id: i32, position: Point<Pixels>, now: Instant) -> Self {
        let mut samples = VecDeque::new();
        samples.push_back((now, position));
        Self { id, page_id, start: position, last: position, started: now, samples, moved: false }
    }

    fn record(&mut self, position: Point<Pixels>, now: Instant) {
        self.last = position;
        self.samples.push_back((now, position));
        while self.samples.len() > 2
            && self.samples.front().is_some_and(|(at, _)| now.duration_since(*at) > VELOCITY_WINDOW)
        {
            self.samples.pop_front();
        }
    }

    /// Finger velocity in window px/s over the last moments of the contact.
    fn velocity(&self, now: Instant) -> (f64, f64) {
        let (Some((from_at, from)), Some((to_at, to))) = (self.samples.front(), self.samples.back()) else {
            return (0.0, 0.0);
        };
        // A finger that rested before lifting does not fling.
        if now.duration_since(*to_at) > VELOCITY_WINDOW {
            return (0.0, 0.0);
        }
        let seconds = to_at.duration_since(*from_at).as_secs_f64();
        if seconds < 1e-3 {
            return (0.0, 0.0);
        }
        (
            f64::from(f32::from(to.x - from.x)) / seconds,
            f64::from(f32::from(to.y - from.y)) / seconds,
        )
    }
}

/// Two-finger zoom in progress.
pub(super) struct Pinch {
    pub distance: f64,
    pub zoom: f64,
}

/// The contacts of one viewport.
#[derive(Default)]
pub(super) struct Touches {
    pub fingers: Vec<Finger>,
    pub pinch: Option<Pinch>,
    /// Page ids already handed out, so a finger keeps its identifier for its life.
    next_page_id: i32,
    /// After a pinch the remaining finger neither pans nor taps.
    pub spent: bool,
    /// Ids of all contacts the page has seen start and not yet end.
    pub page_active: HashMap<TouchId, i32>,
}

impl Touches {
    pub(super) fn begin(&mut self, id: TouchId, position: Point<Pixels>) -> &Finger {
        if self.fingers.is_empty() {
            self.spent = false;
            self.next_page_id = 0;
        }
        let page_id = self.next_page_id;
        self.next_page_id += 1;
        self.page_active.insert(id, page_id);
        self.fingers.push(Finger::new(id, page_id, position, Instant::now()));
        self.fingers.last().expect("finger was just added")
    }

    pub(super) fn find(&mut self, id: TouchId) -> Option<&mut Finger> {
        self.fingers.iter_mut().find(|finger| finger.id == id)
    }

    /// Moves a contact; returns it and the previous position.
    pub(super) fn update(&mut self, id: TouchId, position: Point<Pixels>) -> Option<(i32, Point<Pixels>)> {
        let finger = self.find(id)?;
        let previous = finger.last;
        finger.record(position, Instant::now());
        Some((finger.page_id, previous))
    }

    pub(super) fn finish(&mut self, id: TouchId) -> Option<Finger> {
        let index = self.fingers.iter().position(|finger| finger.id == id)?;
        self.page_active.remove(&id);
        Some(self.fingers.remove(index))
    }

    /// Distance between the first two contacts in window px.
    pub(super) fn spread(&self) -> Option<f64> {
        let [a, b, ..] = self.fingers.as_slice() else {
            return None;
        };
        let dx = f64::from(f32::from(a.last.x - b.last.x));
        let dy = f64::from(f32::from(a.last.y - b.last.y));
        Some((dx * dx + dy * dy).sqrt())
    }

    pub(super) fn is_idle(&self) -> bool {
        self.fingers.is_empty()
    }

    /// Fling velocity of `finger` as the scroll direction (opposite to the finger) in px/s.
    pub(super) fn scroll_velocity(finger: &Finger) -> (f64, f64) {
        let (vx, vy) = finger.velocity(Instant::now());
        (-vx, -vy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};

    fn window_point(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    #[test]
    fn a_resting_finger_does_not_fling() {
        let start = Instant::now();
        let mut finger = Finger::new(TouchId(1), 0, window_point(0.0, 0.0), start);
        finger.record(window_point(0.0, 50.0), start + Duration::from_millis(16));
        let later = start + Duration::from_millis(400);
        assert_eq!(finger.velocity(later), (0.0, 0.0));
    }

    #[test]
    fn velocity_is_distance_over_time() {
        let start = Instant::now();
        let mut finger = Finger::new(TouchId(1), 0, window_point(0.0, 0.0), start);
        finger.record(window_point(0.0, 10.0), start + Duration::from_millis(10));
        finger.record(window_point(0.0, 20.0), start + Duration::from_millis(20));
        let (_, vy) = finger.velocity(start + Duration::from_millis(25));
        assert!((vy - 1000.0).abs() < 1.0, "{vy}");
    }

    #[test]
    fn fingers_keep_their_page_identifier() {
        let mut touches = Touches::default();
        touches.begin(TouchId(10), window_point(0.0, 0.0));
        touches.begin(TouchId(11), window_point(5.0, 5.0));
        assert_eq!(touches.page_active.get(&TouchId(10)), Some(&0));
        assert_eq!(touches.page_active.get(&TouchId(11)), Some(&1));
        touches.finish(TouchId(10));
        assert_eq!(touches.page_active.get(&TouchId(11)), Some(&1));
        assert!(!touches.is_idle());
        touches.finish(TouchId(11));
        assert!(touches.is_idle());
    }

    #[test]
    fn spread_is_the_distance_of_two_contacts() {
        let mut touches = Touches::default();
        touches.begin(TouchId(1), window_point(0.0, 0.0));
        assert_eq!(touches.spread(), None);
        touches.begin(TouchId(2), window_point(3.0, 4.0));
        assert!((touches.spread().unwrap() - 5.0).abs() < 1e-9);
    }
}
