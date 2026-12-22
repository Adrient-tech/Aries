//! Threaded scrolling. The compositor owns the scroll offsets: wheel, touch,
//! keyboard and scrollbar input move a layer at once and the new offset goes
//! back to the page afterwards as a `ScrollReport`.
//!
//! Input that needs the page goes to the page instead: a non-passive wheel
//! listener under the pointer, a scroller using scroll snap, or a tree that
//! has not been committed yet.

use std::collections::HashMap;

use aries_ipc::{DecodeError, Decoder, Encoder, Wire};

use crate::frame::Geometry;
use crate::geometry::{Point, Rect, read_f32, wire_f32};
use crate::layer::{Layer, LayerId, LayerTree, ScrollProps, Scrollbars};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelPhase {
    /// A plain mouse wheel notch: no gesture phases.
    None,
    Began,
    Changed,
    Ended,
    Momentum,
    MomentumEnded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollKey {
    LineUp,
    LineDown,
    LineLeft,
    LineRight,
    PageUp,
    PageDown,
    Home,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    Down,
    Move,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Began,
    Moved,
    Ended,
    Cancelled,
}

/// Input the window hands to the compositor. Positions are viewport CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    /// `delta` is how far the content should move toward larger offsets
    /// (positive y scrolls down).
    Wheel { position: Point, delta: Point, precise: bool, phase: WheelPhase, modifiers: u8 },
    Key { key: ScrollKey, modifiers: u8 },
    Pointer { phase: PointerPhase, position: Point, button: i32 },
    /// `delta` is the scroll amount (opposite to the finger); `velocity` is in
    /// px/s on `Ended` and starts a fling.
    Touch { phase: TouchPhase, position: Point, delta: Point, velocity: Point },
}

/// What the page must still do with an event the compositor looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forward {
    /// Handle it completely (the compositor did not scroll).
    Full,
    /// The compositor scrolled (or the event has no scroll effect): dispatch
    /// DOM events (passive listeners) but do not scroll.
    DispatchOnly,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outcome {
    pub forward: Option<Forward>,
    pub scrolled: bool,
}

impl Outcome {
    const NOTHING: Self = Self { forward: None, scrolled: false };
}

/// A scroll position change the page has to learn about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollReport {
    pub layer: LayerId,
    pub offset: Point,
    /// The newest page-initiated scroll request the compositor applied.
    pub applied_request: u64,
    /// How many times the compositor moved the layer for user input.
    pub user_input_count: u64,
}

impl Wire for ScrollReport {
    fn encode(&self, out: &mut Encoder) {
        self.layer.encode(out);
        self.offset.encode(out);
        out.u64(self.applied_request).u64(self.user_input_count);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            layer: LayerId::decode(input)?,
            offset: Point::decode(input)?,
            applied_request: input.u64()?,
            user_input_count: input.u64()?,
        })
    }
}

/// Scrollbar track and thumb rectangles in the layer's local space.
pub fn scrollbar_rects(
    layer: &Layer,
    props: &ScrollProps,
    bars: &Scrollbars,
    offset: Point,
) -> Vec<(Axis, Rect, Rect)> {
    let (w, h) = (layer.bounds.width, layer.bounds.height);
    let both = bars.vertical && bars.horizontal;
    let corner = if both { bars.thickness } else { 0.0 };
    let mut rects = Vec::new();
    let thumb = |range: f32, port: f32, content: f32, at: f32, min: f32, max: f32| {
        let len = if content > 0.0 { (range * port / content).max(bars.min_thumb).min(range) } else { range };
        let travel = (range - len).max(0.0);
        let along = if max > min { ((at - min) / (max - min)).clamp(0.0, 1.0) } else { 0.0 };
        (len, travel * along)
    };
    if bars.vertical && props.max.y > props.min.y {
        let track = Rect::new(w - bars.thickness, 0.0, bars.thickness, (h - corner).max(0.0));
        let (len, pos) = thumb(track.height, h, layer.content_size.height, offset.y, props.min.y, props.max.y);
        rects.push((Axis::Vertical, track, Rect::new(track.x, track.y + pos, track.width, len)));
    }
    if bars.horizontal && props.max.x > props.min.x {
        let track = Rect::new(0.0, h - bars.thickness, (w - corner).max(0.0), bars.thickness);
        let (len, pos) = thumb(track.width, w, layer.content_size.width, offset.x, props.min.x, props.max.x);
        rects.push((Axis::Horizontal, track, Rect::new(track.x + pos, track.y, len, track.height)));
    }
    rects
}

const WHEEL_SMOOTH_SECONDS: f64 = 0.12;
const LATCH_SECONDS: f64 = 0.5;
const FLING_MIN_SPEED: f32 = 30.0;
const FLING_FRICTION: f32 = 3.0;
const LINE_PX: f32 = 40.0;
const VELOCITY_HOLD_SECONDS: f64 = 0.1;
/// A wheel gesture without an end phase counts as ended after this pause.
const SNAP_DELAY_SECONDS: f64 = 0.15;
/// Overlay scrollbars stay fully visible this long after the last scroll or hover.
const SCROLLBAR_VISIBLE_SECONDS: f64 = 1.0;
/// Then they fade out over this long.
const SCROLLBAR_FADE_SECONDS: f64 = 0.3;
/// The edge stretch relaxes after input stops for this long.
const OVERSCROLL_RELEASE_SECONDS: f64 = 0.08;
/// How fast a released stretch returns (per second, exponential).
const OVERSCROLL_SPRING: f64 = 10.0;
/// Rubber-band resistance: the stretch shown for a raw overscroll `r` in a
/// scroller of size `d` is `d * (1 - 1 / (r * K / d + 1))`.
const OVERSCROLL_RESISTANCE: f32 = 0.55;

/// Shown stretch for an accumulated overscroll along one axis.
fn rubber_band(raw: f32, size: f32) -> f32 {
    if raw == 0.0 || size <= 0.0 {
        return 0.0;
    }
    let shown = size * (1.0 - 1.0 / (raw.abs() * OVERSCROLL_RESISTANCE / size + 1.0));
    shown.copysign(raw)
}

struct Smooth {
    from: Point,
    to: Point,
    start: f64,
    duration: f64,
}

struct Fling {
    velocity: Point,
    last: f64,
}

struct Node {
    offset: Point,
    props: ScrollProps,
    port: (f32, f32),
    smooth: Option<Smooth>,
    fling: Option<Fling>,
    applied_request: u64,
    user_input_count: u64,
    dirty: bool,
    velocity: Point,
    last_move: f64,
    /// Accumulated scroll past the edge (raw, before rubber-banding).
    overscroll: Point,
    /// Last time input pushed past the edge.
    overscroll_input: f64,
    /// Whether the scroller shows an edge stretch (touchpad and touch
    /// gestures on a scroller that does not pass scrolls on).
    elastic: bool,
    /// Last scroll or scrollbar hover, for the overlay scrollbar fade.
    activity: f64,
    /// Offset where the current user scroll began (for snapping).
    snap_start: Option<Point>,
    /// The user scroll ended: snap once motion stops.
    snap_pending: bool,
    /// Offsets reported to the page lately: a page request that only echoes
    /// one of them is the page catching up, not a new scroll.
    recent: std::collections::VecDeque<Point>,
    /// Anchor box of the commit before this one.
    anchor: Option<crate::layer::ScrollAnchorHint>,
}

struct Capture {
    layer: LayerId,
    axis: Axis,
    /// Pointer distance from the thumb start along the track when it was grabbed.
    grab: f32,
}

struct Latch {
    layer: LayerId,
    last: f64,
}

#[derive(Default)]
pub struct ScrollController {
    nodes: HashMap<LayerId, Node>,
    capture: Option<Capture>,
    latch: Option<Latch>,
    touch: Option<LayerId>,
}

impl ScrollController {
    pub fn offset(&self, id: LayerId) -> Option<Point> {
        self.nodes.get(&id).map(|node| node.offset)
    }

    pub fn velocity(&self, id: LayerId) -> Point {
        self.nodes.get(&id).map_or(Point::ZERO, |node| node.velocity)
    }

    pub fn is_active(&self) -> bool {
        self.nodes.values().any(|n| {
            n.smooth.is_some() || n.fling.is_some() || n.velocity != Point::ZERO || n.overscroll != Point::ZERO
        })
    }

    /// True while an overlay scrollbar is fading (frames are still needed).
    pub fn is_fading(&self, now: f64) -> bool {
        self.nodes
            .values()
            .any(|n| now - n.activity < SCROLLBAR_VISIBLE_SECONDS + SCROLLBAR_FADE_SECONDS)
    }

    /// Opacity of a scroller's overlay scrollbars at `now` (0 when hidden).
    pub fn scrollbar_alpha(&self, id: LayerId, now: f64) -> f32 {
        let Some(node) = self.nodes.get(&id) else { return 0.0 };
        let idle = now - node.activity;
        if idle <= SCROLLBAR_VISIBLE_SECONDS {
            1.0
        } else {
            (1.0 - (idle - SCROLLBAR_VISIBLE_SECONDS) / SCROLLBAR_FADE_SECONDS).clamp(0.0, 1.0) as f32
        }
    }

    /// The edge stretch shown for a scroller, in content pixels (positive
    /// past the end, negative before the start).
    pub fn overscroll(&self, id: LayerId) -> Point {
        self.nodes.get(&id).map_or(Point::ZERO, |node| {
            Point::new(rubber_band(node.overscroll.x, node.port.0), rubber_band(node.overscroll.y, node.port.1))
        })
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Takes a commit. The compositor keeps its own offsets; only a page
    /// request with a new id moves a scroller.
    pub fn sync(&mut self, tree: &LayerTree, now: f64) {
        let alive: std::collections::HashSet<LayerId> =
            tree.layers.iter().filter(|l| l.scroll.is_some()).map(|l| l.id).collect();
        self.nodes.retain(|id, _| alive.contains(id));
        if self.capture.as_ref().is_some_and(|c| !alive.contains(&c.layer)) {
            self.capture = None;
        }
        for layer in &tree.layers {
            let Some(props) = &layer.scroll else { continue };
            let port = (layer.bounds.width, layer.bounds.height);
            let node = self.nodes.entry(layer.id).or_insert_with(|| Node {
                offset: clamp(props.offset, props),
                props: props.clone(),
                port,
                smooth: None,
                fling: None,
                applied_request: 0,
                user_input_count: 0,
                dirty: false,
                velocity: Point::ZERO,
                last_move: now,
                overscroll: Point::ZERO,
                overscroll_input: now,
                elastic: !props.chain_x && !props.chain_y,
                activity: f64::NEG_INFINITY,
                snap_start: None,
                snap_pending: false,
                recent: std::collections::VecDeque::new(),
                anchor: None,
            });
            node.props = props.clone();
            node.port = port;
            // Scroll anchoring on this thread: the anchor box moved in the
            // document (an image loaded above it), so this scroller moves by
            // the same amount, whatever its scroll animation is doing. A page
            // scroll request in the same commit still wins, below.
            if let (Some(old), Some(new)) = (node.anchor, props.anchor)
                && old.key == new.key
            {
                let delta = new.top - old.top;
                if delta.is_finite() && delta.abs() >= 0.5 && delta.abs() <= port.1.max(1.0) * 8.0 {
                    let moved = clamp(Point::new(node.offset.x, node.offset.y + delta), props);
                    if moved != node.offset {
                        node.offset = moved;
                        node.dirty = true;
                    }
                    if let Some(smooth) = &mut node.smooth {
                        smooth.from.y += delta;
                        smooth.to.y = (smooth.to.y + delta).clamp(props.min.y, props.max.y);
                    }
                    if let Some(start) = &mut node.snap_start {
                        start.y += delta;
                    }
                }
            }
            node.anchor = props.anchor;
            let clamped = clamp(node.offset, props);
            if clamped != node.offset {
                node.offset = clamped;
                node.dirty = true;
            }
            if let Some(request) = props.request
                && request.id > node.applied_request
                && node.recent.iter().any(|seen| (seen.x - request.offset.x).abs() < 0.5 && (seen.y - request.offset.y).abs() < 0.5)
            {
                node.applied_request = request.id;
            }
            if let Some(request) = props.request
                && request.id > node.applied_request
            {
                node.applied_request = request.id;
                let target = clamp(request.offset, props);
                node.fling = None;
                if request.smooth && target != node.offset {
                    node.smooth = Some(Smooth {
                        from: node.offset,
                        to: target,
                        start: now,
                        duration: smooth_duration(node.offset, target),
                    });
                } else {
                    node.smooth = None;
                    node.offset = target;
                }
                // The page learns that its request was applied, even when the offset did not change.
                node.dirty = true;
            }
        }
    }

    /// Moves scroll animations and flings. Returns true while they run.
    pub fn tick(&mut self, now: f64) -> bool {
        let mut active = false;
        for node in self.nodes.values_mut() {
            if let Some(smooth) = &node.smooth {
                let t = ((now - smooth.start) / smooth.duration).clamp(0.0, 1.0);
                let eased = 1.0 - (1.0 - t).powi(3);
                let next = Point::new(
                    smooth.from.x + (smooth.to.x - smooth.from.x) * eased as f32,
                    smooth.from.y + (smooth.to.y - smooth.from.y) * eased as f32,
                );
                let done = t >= 1.0;
                let to = smooth.to;
                move_node(node, if done { to } else { next }, now, false);
                if done {
                    node.smooth = None;
                } else {
                    active = true;
                }
            }
            if let Some(fling) = &mut node.fling {
                let dt = (now - fling.last).max(0.0) as f32;
                fling.last = now;
                fling.velocity = Point::new(
                    fling.velocity.x * (-FLING_FRICTION * dt).exp(),
                    fling.velocity.y * (-FLING_FRICTION * dt).exp(),
                );
                let v = fling.velocity;
                let speed = (v.x * v.x + v.y * v.y).sqrt();
                let target = clamp(Point::new(node.offset.x + v.x * dt, node.offset.y + v.y * dt), &node.props);
                let blocked = target == node.offset;
                move_node(node, target, now, false);
                if speed < FLING_MIN_SPEED || blocked {
                    node.fling = None;
                } else {
                    active = true;
                }
            }
            if node.overscroll != Point::ZERO && now - node.overscroll_input > OVERSCROLL_RELEASE_SECONDS {
                let dt = (now - node.overscroll_input - OVERSCROLL_RELEASE_SECONDS).min(0.05);
                let keep = (-OVERSCROLL_SPRING * dt.max(1.0 / 240.0)).exp() as f32;
                node.overscroll = Point::new(node.overscroll.x * keep, node.overscroll.y * keep);
                if node.overscroll.x.abs() < 0.5 {
                    node.overscroll.x = 0.0;
                }
                if node.overscroll.y.abs() < 0.5 {
                    node.overscroll.y = 0.0;
                }
                active |= node.overscroll != Point::ZERO;
            } else if node.overscroll != Point::ZERO {
                active = true;
            }
            // A finished user scroll on a snap container lands on a snap position.
            if node.snap_pending && node.fling.is_none() && node.smooth.is_none() && now - node.last_move > SNAP_DELAY_SECONDS {
                node.snap_pending = false;
                let start = node.snap_start.take().unwrap_or(node.offset);
                if let Some(snap) = node.props.snap.as_ref().filter(|snap| !snap.is_empty()) {
                    let target = clamp(snap.snap_end(start, node.offset), &node.props);
                    if target != node.offset {
                        node.smooth = Some(Smooth { from: node.offset, to: target, start: now, duration: smooth_duration(node.offset, target) });
                        active = true;
                    }
                }
            } else if node.snap_pending {
                active = true;
            }
            if node.velocity != Point::ZERO && now - node.last_move > VELOCITY_HOLD_SECONDS {
                node.velocity = Point::ZERO;
            } else if node.velocity != Point::ZERO {
                active = true;
            }
        }
        active
    }

    pub fn take_reports(&mut self) -> Vec<ScrollReport> {
        let mut reports = Vec::new();
        for (id, node) in &mut self.nodes {
            if node.dirty {
                node.dirty = false;
                node.recent.push_back(node.offset);
                if node.recent.len() > 16 {
                    node.recent.pop_front();
                }
                reports.push(ScrollReport {
                    layer: *id,
                    offset: node.offset,
                    applied_request: node.applied_request,
                    user_input_count: node.user_input_count,
                });
            }
        }
        reports.sort_by_key(|r| r.layer);
        reports
    }

    pub fn handle(&mut self, tree: &LayerTree, geometry: &Geometry, event: &InputEvent, now: f64) -> Outcome {
        match *event {
            InputEvent::Wheel { position, delta, precise, phase, modifiers } => {
                // Ctrl+wheel zooms: the page side owns it.
                if modifiers & 0b0010 != 0 || modifiers & 0b1000 != 0 {
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                }
                // A modal dialog, overlay, or body overflow:hidden is active:
                // block compositor scrolling so the page behind does not move.
                if tree.scroll_locked {
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                }
                self.wheel(tree, geometry, position, delta, precise, phase, now)
            }
            InputEvent::Key { key, modifiers } => {
                if modifiers & 0b1011 != 0 || !tree.keyboard_scroll {
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                }
                // Keys go to the page when scroll is locked (e.g. the dialog itself
                // handles arrow keys / Space / Page Down for its own content).
                if tree.scroll_locked {
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                }
                self.key(tree, geometry, key, now)
            }
            // Pointer events (scrollbar drags) are not blocked: the user may
            // still be interacting with the overlay's own scrollbar.
            InputEvent::Pointer { phase, position, .. } => self.pointer(tree, geometry, phase, position, now),
            InputEvent::Touch { phase, position, delta, velocity } => {
                // Touch scrolling is blocked the same way as wheel.
                if tree.scroll_locked {
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                }
                self.touch(tree, geometry, phase, position, delta, velocity, now)
            }
        }
    }

    fn target_chain(&mut self, tree: &LayerTree, geometry: &Geometry, position: Point) -> Option<Vec<usize>> {
        let start = geometry.hit_test(tree, position).or_else(|| (!tree.layers.is_empty()).then_some(0))?;
        Some(geometry.ancestry(tree, start))
    }

    /// A non-passive listener region under the point, anywhere up the chain.
    fn blocked_by_page(tree: &LayerTree, geometry: &Geometry, chain: &[usize], position: Point) -> bool {
        chain.iter().any(|&i| {
            let layer = &tree.layers[i];
            !layer.blocking_wheel.is_empty()
                && geometry
                    .to_content(i, position)
                    .is_some_and(|p| layer.blocking_wheel.iter().any(|r| r.contains(p)))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn wheel(
        &mut self,
        tree: &LayerTree,
        geometry: &Geometry,
        position: Point,
        delta: Point,
        precise: bool,
        phase: WheelPhase,
        now: f64,
    ) -> Outcome {
        let Some(chain) = self.target_chain(tree, geometry, position) else {
            return Outcome { forward: Some(Forward::Full), scrolled: false };
        };
        if Self::blocked_by_page(tree, geometry, &chain, position) {
            return Outcome { forward: Some(Forward::Full), scrolled: false };
        }
        // A gesture keeps scrolling the layer it started on, even when the
        // pointer moves over another scroller, until it ends or goes idle.
        let latched = self
            .latch
            .as_ref()
            .filter(|l| !matches!(phase, WheelPhase::Began) && now - l.last < LATCH_SECONDS)
            .map(|l| l.layer);
        let scrollers: Vec<LayerId> = match latched {
            Some(id) if self.nodes.contains_key(&id) => vec![id],
            _ => chain
                .iter()
                .map(|&i| tree.layers[i].id)
                .filter(|id| self.nodes.contains_key(id))
                .collect(),
        };
        let mut remaining = delta;
        let mut first: Option<LayerId> = None;
        let mut scrolled = false;
        let scroller_ids = scrollers.clone();
        let mut elastic_left = Point::ZERO;
        for id in scrollers {
            let Some(node) = self.nodes.get_mut(&id) else { continue };
            let (can_x, can_y) = (node.props.allow_x, node.props.allow_y);
            let base = node.smooth.as_ref().map_or(node.offset, |s| s.to);
            let wanted = Point::new(
                if can_x { base.x + remaining.x } else { base.x },
                if can_y { base.y + remaining.y } else { base.y },
            );
            let target = clamp(wanted, &node.props);
            let used = Point::new(target.x - base.x, target.y - base.y);
            if used != Point::ZERO {
                note_user_scroll(node);
            }
            if node.props.main_thread.any() && (remaining.x != 0.0 || remaining.y != 0.0) && used != Point::ZERO {
                // Snap points are the page's decision: nothing was changed here.
                return Outcome { forward: Some(Forward::Full), scrolled: false };
            }
            if used != Point::ZERO {
                if first.is_none() {
                    first = Some(id);
                }
                scrolled = true;
                node.fling = None;
                node.user_input_count += 1;
                if precise || matches!(phase, WheelPhase::Changed | WheelPhase::Momentum) {
                    node.smooth = None;
                    move_node(node, target, now, true);
                } else {
                    node.smooth = Some(Smooth {
                        from: node.offset,
                        to: target,
                        start: now,
                        duration: WHEEL_SMOOTH_SECONDS,
                    });
                }
            }
            // What is left goes to the next scroller only when this one lets it chain.
            // A scroller that keeps its scrolls still stretches with what is left.
            if can_x {
                if node.props.chain_x {
                    remaining.x -= used.x;
                } else {
                    elastic_left.x = remaining.x;
                    remaining.x = 0.0;
                }
            }
            if can_y {
                if node.props.chain_y {
                    remaining.y -= used.y;
                } else {
                    elastic_left.y = remaining.y;
                    remaining.y = 0.0;
                }
            }
            if remaining == Point::ZERO {
                break;
            }
        }
        // A touchpad gesture pushing past the edge of a scroller that keeps
        // its scrolls stretches it; the stretch springs back when it stops.
        let stretch = if precise && remaining != Point::ZERO { remaining } else { elastic_left };
        if stretch != Point::ZERO {
            let elastic = scroller_ids
                .iter()
                .rev()
                .copied()
                .find(|id| self.nodes.get(id).is_some_and(|node| node.elastic && !node.props.main_thread.any()));
            if let Some(node) = elastic.and_then(|id| self.nodes.get_mut(&id)) {
                add_overscroll(node, stretch, now);
            }
        }
        if let Some(id) = first {
            self.latch = Some(Latch { layer: id, last: now });
        } else if let Some(latch) = &mut self.latch {
            latch.last = now;
        }
        if matches!(phase, WheelPhase::Ended | WheelPhase::MomentumEnded) {
            self.latch = None;
        }
        Outcome { forward: Some(Forward::DispatchOnly), scrolled }
    }

    fn key(&mut self, tree: &LayerTree, geometry: &Geometry, key: ScrollKey, now: f64) -> Outcome {
        let start = tree
            .keyboard_target
            .and_then(|id| geometry.index.get(&id).copied())
            .or_else(|| tree.layers.iter().position(|l| l.scroll.is_some()));
        let Some(start) = start else {
            return Outcome { forward: Some(Forward::Full), scrolled: false };
        };
        let chain = geometry.ancestry(tree, start);
        for i in chain {
            let id = tree.layers[i].id;
            let Some(node) = self.nodes.get_mut(&id) else { continue };
            let page = node.port.1 * 0.875;
            let base = node.smooth.as_ref().map_or(node.offset, |s| s.to);
            let wanted = match key {
                ScrollKey::LineUp => Point::new(base.x, base.y - LINE_PX),
                ScrollKey::LineDown => Point::new(base.x, base.y + LINE_PX),
                ScrollKey::LineLeft => Point::new(base.x - LINE_PX, base.y),
                ScrollKey::LineRight => Point::new(base.x + LINE_PX, base.y),
                ScrollKey::PageUp => Point::new(base.x, base.y - page),
                ScrollKey::PageDown => Point::new(base.x, base.y + page),
                ScrollKey::Home => Point::new(base.x, node.props.min.y),
                ScrollKey::End => Point::new(base.x, node.props.max.y),
            };
            let target = clamp(wanted, &node.props);
            if target == base {
                if node.props.chain_y || node.props.chain_x {
                    continue;
                }
                break;
            }
            if node.props.main_thread.any() {
                return Outcome { forward: Some(Forward::Full), scrolled: false };
            }
            let target = match node.props.snap.as_ref().filter(|snap| !snap.is_empty()) {
                Some(snap) => clamp(snap.snap_end_and_direction(base, target), &node.props),
                None => target,
            };
            node.fling = None;
            node.user_input_count += 1;
            node.smooth = Some(Smooth { from: node.offset, to: target, start: now, duration: smooth_duration(node.offset, target) });
            node.dirty = true;
            return Outcome { forward: Some(Forward::DispatchOnly), scrolled: true };
        }
        Outcome { forward: Some(Forward::DispatchOnly), scrolled: false }
    }

    fn pointer(
        &mut self,
        tree: &LayerTree,
        geometry: &Geometry,
        phase: PointerPhase,
        position: Point,
        now: f64,
    ) -> Outcome {
        match phase {
            PointerPhase::Down => {
                for (i, layer) in tree.layers.iter().enumerate().rev() {
                    let (Some(bars), Some(props)) = (&layer.scrollbars, &layer.scroll) else { continue };
                    if geometry.hidden[i] || !geometry.world[i].is_axis_aligned() {
                        continue;
                    }
                    let Some(node) = self.nodes.get_mut(&layer.id) else { continue };
                    let Some(inverse) = geometry.world[i].invert() else { continue };
                    let local = inverse.map_point(position);
                    for (axis, track, thumb) in scrollbar_rects(layer, props, bars, node.offset) {
                        if !track.contains(local) {
                            continue;
                        }
                        if node.props.main_thread.any() {
                            return Outcome { forward: Some(Forward::Full), scrolled: false };
                        }
                        if thumb.contains(local) {
                            let grab = match axis {
                                Axis::Vertical => local.y - thumb.y,
                                Axis::Horizontal => local.x - thumb.x,
                            };
                            node.smooth = None;
                            node.fling = None;
                            self.capture = Some(Capture { layer: layer.id, axis, grab });
                        } else {
                            // A click in the track pages toward the pointer.
                            let page = match axis {
                                Axis::Vertical => node.port.1 * 0.875,
                                Axis::Horizontal => node.port.0 * 0.875,
                            };
                            let toward = match axis {
                                Axis::Vertical => if local.y < thumb.y { -page } else { page },
                                Axis::Horizontal => if local.x < thumb.x { -page } else { page },
                            };
                            let base = node.smooth.as_ref().map_or(node.offset, |s| s.to);
                            let wanted = match axis {
                                Axis::Vertical => Point::new(base.x, base.y + toward),
                                Axis::Horizontal => Point::new(base.x + toward, base.y),
                            };
                            let target = clamp(wanted, &node.props);
                            node.user_input_count += 1;
                            node.smooth = Some(Smooth {
                                from: node.offset,
                                to: target,
                                start: now,
                                duration: smooth_duration(node.offset, target),
                            });
                            node.dirty = true;
                        }
                        return Outcome { forward: None, scrolled: true };
                    }
                }
                Outcome { forward: Some(Forward::Full), scrolled: false }
            }
            PointerPhase::Move => {
                let Some(capture) = &self.capture else {
                    // A pointer over an overlay scrollbar shows it.
                    for (i, layer) in tree.layers.iter().enumerate().rev() {
                        let (Some(bars), Some(props)) = (&layer.scrollbars, &layer.scroll) else { continue };
                        let Some(inverse) = geometry.world[i].invert() else { continue };
                        let local = inverse.map_point(position);
                        let Some(node) = self.nodes.get_mut(&layer.id) else { continue };
                        if scrollbar_rects(layer, props, bars, node.offset)
                            .iter()
                            .any(|(_, track, _)| track.inflate(4.0).contains(local))
                        {
                            node.activity = now;
                            break;
                        }
                    }
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                };
                let (id, axis, grab) = (capture.layer, capture.axis, capture.grab);
                let Some(i) = geometry.index.get(&id).copied() else {
                    self.capture = None;
                    return Outcome::NOTHING;
                };
                let layer = &tree.layers[i];
                let (Some(bars), Some(node)) = (&layer.scrollbars, self.nodes.get_mut(&id)) else {
                    self.capture = None;
                    return Outcome::NOTHING;
                };
                let Some(inverse) = geometry.world[i].invert() else { return Outcome::NOTHING };
                let local = inverse.map_point(position);
                let Some((_, track, thumb)) = scrollbar_rects(layer, &node.props, bars, node.offset)
                    .into_iter()
                    .find(|(a, ..)| *a == axis)
                else {
                    return Outcome::NOTHING;
                };
                let (start, range, thumb_len, at, min, max) = match axis {
                    Axis::Vertical => (track.y, track.height, thumb.height, local.y, node.props.min.y, node.props.max.y),
                    Axis::Horizontal => (track.x, track.width, thumb.width, local.x, node.props.min.x, node.props.max.x),
                };
                let travel = (range - thumb_len).max(1.0);
                let fraction = ((at - grab - start) / travel).clamp(0.0, 1.0);
                let value = min + (max - min) * fraction;
                let wanted = match axis {
                    Axis::Vertical => Point::new(node.offset.x, value),
                    Axis::Horizontal => Point::new(value, node.offset.y),
                };
                node.user_input_count += 1;
                note_user_scroll(node);
                move_node(node, clamp(wanted, &node.props), now, true);
                Outcome { forward: None, scrolled: true }
            }
            PointerPhase::Up => {
                if self.capture.take().is_some() {
                    Outcome { forward: None, scrolled: false }
                } else {
                    Outcome { forward: Some(Forward::Full), scrolled: false }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn touch(
        &mut self,
        tree: &LayerTree,
        geometry: &Geometry,
        phase: TouchPhase,
        position: Point,
        delta: Point,
        velocity: Point,
        now: f64,
    ) -> Outcome {
        match phase {
            TouchPhase::Began => {
                self.touch = None;
                let Some(chain) = self.target_chain(tree, geometry, position) else {
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                };
                if Self::blocked_by_page(tree, geometry, &chain, position) {
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                }
                self.touch = chain
                    .iter()
                    .map(|&i| tree.layers[i].id)
                    .find(|id| self.nodes.contains_key(id));
                // A touch stops a running fling.
                for node in self.nodes.values_mut() {
                    node.fling = None;
                }
                Outcome { forward: Some(Forward::DispatchOnly), scrolled: false }
            }
            TouchPhase::Moved => {
                let Some(start) = self.touch else {
                    return Outcome { forward: Some(Forward::Full), scrolled: false };
                };
                let mut chain: Vec<LayerId> = Vec::new();
                if let Some(i) = geometry.index.get(&start).copied() {
                    chain.extend(geometry.ancestry(tree, i).into_iter().map(|i| tree.layers[i].id));
                }
                let mut remaining = delta;
                let mut scrolled = false;
                for id in chain {
                    let Some(node) = self.nodes.get_mut(&id) else { continue };
                    if node.props.main_thread.any() {
                        return Outcome { forward: Some(Forward::Full), scrolled: false };
                    }
                    let wanted = Point::new(
                        node.offset.x + if node.props.allow_x { remaining.x } else { 0.0 },
                        node.offset.y + if node.props.allow_y { remaining.y } else { 0.0 },
                    );
                    let target = clamp(wanted, &node.props);
                    let used = Point::new(target.x - node.offset.x, target.y - node.offset.y);
                    if used != Point::ZERO {
                        scrolled = true;
                        node.user_input_count += 1;
                        node.smooth = None;
                        note_user_scroll(node);
                        move_node(node, target, now, true);
                    }
                    if used.x != 0.0 || !node.props.chain_x {
                        remaining.x = if node.props.chain_x { remaining.x - used.x } else { 0.0 };
                    }
                    if used.y != 0.0 || !node.props.chain_y {
                        remaining.y = if node.props.chain_y { remaining.y - used.y } else { 0.0 };
                    }
                    if remaining == Point::ZERO {
                        break;
                    }
                }
                if remaining != Point::ZERO
                    && let Some(node) = self.nodes.get_mut(&start).filter(|node| node.elastic)
                {
                    add_overscroll(node, remaining, now);
                }
                Outcome { forward: Some(Forward::DispatchOnly), scrolled }
            }
            TouchPhase::Ended => {
                if let Some(id) = self.touch.take()
                    && let Some(node) = self.nodes.get_mut(&id)
                {
                    let speed = (velocity.x * velocity.x + velocity.y * velocity.y).sqrt();
                    if speed > FLING_MIN_SPEED * 4.0 && !node.props.main_thread.any() {
                        node.fling = Some(Fling { velocity, last: now });
                    }
                }
                Outcome { forward: Some(Forward::DispatchOnly), scrolled: false }
            }
            TouchPhase::Cancelled => {
                self.touch = None;
                Outcome { forward: Some(Forward::DispatchOnly), scrolled: false }
            }
        }
    }
}

fn clamp(offset: Point, props: &ScrollProps) -> Point {
    let clamp_axis = |v: f32, min: f32, max: f32| {
        if !v.is_finite() {
            return min;
        }
        v.clamp(min.min(max), max.max(min))
    };
    Point::new(clamp_axis(offset.x, props.min.x, props.max.x), clamp_axis(offset.y, props.min.y, props.max.y))
}

fn smooth_duration(from: Point, to: Point) -> f64 {
    let distance = f64::from(((to.x - from.x).powi(2) + (to.y - from.y).powi(2)).sqrt());
    (0.15 + 0.0003 * distance.min(2000.0)).min(0.75)
}

/// Sets the offset, tracks the speed (for fast-scroll tile policy) and marks it for reporting.
fn move_node(node: &mut Node, target: Point, now: f64, user: bool) {
    if target == node.offset {
        return;
    }
    let dt = (now - node.last_move).max(1.0 / 240.0) as f32;
    let instant = Point::new((target.x - node.offset.x) / dt, (target.y - node.offset.y) / dt);
    // Smooth the speed so one long frame does not flip the tile policy.
    node.velocity = Point::new(
        node.velocity.x * 0.5 + instant.x * 0.5,
        node.velocity.y * 0.5 + instant.y * 0.5,
    );
    node.last_move = now;
    node.offset = target;
    node.dirty = true;
    node.activity = now;
    // Scrolling back from an edge takes the stretch first.
    if user {
        node.overscroll = Point::ZERO;
    }
}

/// Adds overscroll along the axes the scroller can scroll.
fn add_overscroll(node: &mut Node, by: Point, now: f64) {
    let limit = |size: f32| size * 4.0;
    if node.props.allow_x {
        node.overscroll.x = (node.overscroll.x + by.x).clamp(-limit(node.port.0), limit(node.port.0));
    }
    if node.props.allow_y {
        node.overscroll.y = (node.overscroll.y + by.y).clamp(-limit(node.port.1), limit(node.port.1));
    }
    node.overscroll_input = now;
    node.activity = now;
}

/// Records the start of a user scroll and asks for a snap when it settles.
fn note_user_scroll(node: &mut Node) {
    if node.props.snap.is_some() {
        if node.snap_start.is_none() {
            node.snap_start = Some(node.offset);
        }
        node.snap_pending = true;
    }
}

#[allow(dead_code)]
fn _wire_helpers_used() {
    let _ = (read_f32, wire_f32);
}
