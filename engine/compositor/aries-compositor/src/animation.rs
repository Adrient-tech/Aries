//! Animations the compositor ticks without the page thread: `transform` and
//! `opacity` from CSS animations, CSS transitions and Web Animations. A
//! transition is a two-keyframe animation.
//!
//! Timing follows Web Animations: local time = (timeline time - start) * rate;
//! the active duration is `duration * iterations`; direction and fill decide
//! the output outside the active phase.

use aries_ipc::{DecodeError, Decoder, Encoder, Wire};

use crate::geometry::{Point, Transform, read_f32, wire_f32};
use crate::layer::LayerId;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StepJump {
    Start,
    End,
    Both,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Easing {
    Linear,
    CubicBezier { x1: f32, y1: f32, x2: f32, y2: f32 },
    Steps { count: u32, jump: StepJump },
}

impl Easing {
    pub const EASE: Self = Self::CubicBezier { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 };

    /// Maps input progress to output progress.
    pub fn apply(self, t: f64) -> f64 {
        match self {
            Self::Linear => t,
            Self::CubicBezier { x1, y1, x2, y2 } => {
                if t <= 0.0 {
                    return 0.0;
                }
                if t >= 1.0 {
                    return 1.0;
                }
                let (x1, y1, x2, y2) = (f64::from(x1), f64::from(y1), f64::from(x2), f64::from(y2));
                let curve = |a: f64, b: f64, s: f64| {
                    let inv = 1.0 - s;
                    3.0 * inv * inv * s * a + 3.0 * inv * s * s * b + s * s * s
                };
                // Newton steps on x(s) = t, then bisection as a safe fallback.
                let mut s = t;
                for _ in 0..8 {
                    let x = curve(x1, x2, s) - t;
                    if x.abs() < 1e-7 {
                        return curve(y1, y2, s);
                    }
                    let d = 3.0 * (1.0 - s).powi(2) * x1
                        + 6.0 * (1.0 - s) * s * (x2 - x1)
                        + 3.0 * s * s * (1.0 - x2);
                    if d.abs() < 1e-6 {
                        break;
                    }
                    s -= x / d;
                }
                let (mut lo, mut hi) = (0.0, 1.0);
                s = t;
                for _ in 0..40 {
                    let x = curve(x1, x2, s);
                    if (x - t).abs() < 1e-7 {
                        break;
                    }
                    if x < t {
                        lo = s;
                    } else {
                        hi = s;
                    }
                    s = (lo + hi) / 2.0;
                }
                curve(y1, y2, s)
            }
            Self::Steps { count, jump } => {
                let count = f64::from(count.max(1));
                let steps = match jump {
                    StepJump::Both => count + 1.0,
                    StepJump::None => count - 1.0,
                    _ => count,
                };
                let offset = match jump {
                    StepJump::Start | StepJump::Both => 1.0,
                    _ => 0.0,
                };
                if t >= 1.0 {
                    return 1.0;
                }
                if steps <= 0.0 {
                    return if t >= 1.0 { 1.0 } else { 0.0 };
                }
                (((t * count).floor() + offset) / steps).clamp(0.0, 1.0)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TransformOp {
    Translate(f32, f32),
    Scale(f32, f32),
    Rotate(f32),
    Skew(f32, f32),
    Matrix(Transform),
}

impl TransformOp {
    fn same_kind(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    fn identity_like(&self) -> Self {
        match self {
            Self::Translate(..) => Self::Translate(0.0, 0.0),
            Self::Scale(..) => Self::Scale(1.0, 1.0),
            Self::Rotate(_) => Self::Rotate(0.0),
            Self::Skew(..) => Self::Skew(0.0, 0.0),
            Self::Matrix(_) => Self::Matrix(Transform::IDENTITY),
        }
    }

    fn to_transform(self) -> Transform {
        match self {
            Self::Translate(x, y) => Transform::translation(x, y),
            Self::Scale(x, y) => Transform::scale(x, y),
            Self::Rotate(r) => Transform::rotation(r),
            Self::Skew(x, y) => Transform::skew(x, y),
            Self::Matrix(m) => m,
        }
    }
}

/// A CSS transform list with lengths already resolved to pixels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransformList(pub Vec<TransformOp>);

impl TransformList {
    pub fn to_transform(&self) -> Transform {
        self.0.iter().fold(Transform::IDENTITY, |acc, op| acc.after(&op.to_transform()))
    }

    /// Interpolates per operation when both lists have the same shape (after
    /// padding the shorter one with identity operations), else through matrix
    /// decomposition, as CSS Transforms requires.
    pub fn interpolate(&self, to: &Self, t: f32) -> Transform {
        let (from_ops, to_ops) = (&self.0, &to.0);
        let len = from_ops.len().max(to_ops.len());
        let mut matching = true;
        let mut pairs = Vec::with_capacity(len);
        for i in 0..len {
            match (from_ops.get(i), to_ops.get(i)) {
                (Some(a), Some(b)) if a.same_kind(b) => pairs.push((*a, *b)),
                (Some(a), None) => pairs.push((*a, a.identity_like())),
                (None, Some(b)) => pairs.push((b.identity_like(), *b)),
                _ => {
                    matching = false;
                    break;
                }
            }
        }
        let mix = |a: f32, b: f32| a + (b - a) * t;
        if matching {
            let mut result = Transform::IDENTITY;
            for (a, b) in pairs {
                let op = match (a, b) {
                    (TransformOp::Translate(ax, ay), TransformOp::Translate(bx, by)) => {
                        TransformOp::Translate(mix(ax, bx), mix(ay, by))
                    }
                    (TransformOp::Scale(ax, ay), TransformOp::Scale(bx, by)) => {
                        TransformOp::Scale(mix(ax, bx), mix(ay, by))
                    }
                    (TransformOp::Rotate(a), TransformOp::Rotate(b)) => TransformOp::Rotate(mix(a, b)),
                    (TransformOp::Skew(ax, ay), TransformOp::Skew(bx, by)) => {
                        TransformOp::Skew(mix(ax, bx), mix(ay, by))
                    }
                    (TransformOp::Matrix(a), TransformOp::Matrix(b)) => {
                        match (a.decompose(), b.decompose()) {
                            (Some(da), Some(db)) => TransformOp::Matrix(da.lerp(&db, t).recompose()),
                            _ => TransformOp::Matrix(if t < 0.5 { a } else { b }),
                        }
                    }
                    _ => continue,
                };
                result = result.after(&op.to_transform());
            }
            return result;
        }
        match (self.to_transform().decompose(), to.to_transform().decompose()) {
            (Some(a), Some(b)) => a.lerp(&b, t).recompose(),
            // A singular end cannot be decomposed: switch halfway, like a discrete property.
            _ => {
                if t < 0.5 {
                    self.to_transform()
                } else {
                    to.to_transform()
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Transform(TransformList),
    Opacity(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Keyframe {
    /// Position in 0..=1; keyframes are sorted by offset.
    pub offset: f32,
    pub value: Value,
    /// Easing from this keyframe to the next.
    pub easing: Easing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    None,
    Forwards,
    Backwards,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Property {
    Transform,
    Opacity,
}

/// How an effect combines with the effects below it on the same property of
/// the same layer (Web Animations `composite`). Samples of an `Add` or
/// `Accumulate` effect are relative: identity transform, zero opacity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Composite {
    Replace,
    Add,
    Accumulate,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnimationSpec {
    /// Chosen by the page thread; stable across the animation's life.
    pub id: u64,
    pub layer: LayerId,
    pub property: Property,
    pub keyframes: Vec<Keyframe>,
    /// Seconds.
    pub duration: f64,
    pub delay: f64,
    pub end_delay: f64,
    /// May be `f64::INFINITY`.
    pub iterations: f64,
    pub iteration_start: f64,
    pub direction: Direction,
    pub fill: Fill,
    pub playback_rate: f64,
    /// Easing of the whole effect (Web Animations `easing`), applied to iteration progress.
    pub easing: Easing,
    /// The animation's current time on the page thread when it was sent. The
    /// compositor derives its start time from this, so an animation that began
    /// earlier on the page continues at the same position.
    pub current_time: f64,
    pub paused: bool,
    /// Effects on one (layer, property) form a stack: they are combined in
    /// ascending `order` (composite order), ties by `id`.
    pub composite: Composite,
    pub order: u32,
    /// Driven by a scroller's offset instead of the clock.
    pub timeline: Option<ScrollTimeline>,
}

/// Local time `scale * (offset - start) / (end - start)` along one axis of a scroller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollTimeline {
    pub source: LayerId,
    pub vertical: bool,
    pub start: f32,
    pub end: f32,
    pub scale: f64,
}

impl ScrollTimeline {
    pub fn local_time(&self, offset: crate::geometry::Point) -> f64 {
        let at = if self.vertical { offset.y } else { offset.x };
        let span = self.end - self.start;
        let progress = if span.abs() < 1e-3 { if at >= self.start { 1.0 } else { 0.0 } } else { (at - self.start) / span };
        f64::from(progress) * self.scale
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SpecError {
    NoKeyframes,
    PropertyMismatch,
    BadTiming,
    OffsetsUnsorted,
}

impl AnimationSpec {
    pub fn validate(&self) -> Result<(), SpecError> {
        if self.keyframes.len() < 2 {
            return Err(SpecError::NoKeyframes);
        }
        let mut last = 0.0f32;
        for frame in &self.keyframes {
            let matches = matches!(
                (&frame.value, self.property),
                (Value::Transform(_), Property::Transform) | (Value::Opacity(_), Property::Opacity)
            );
            if !matches {
                return Err(SpecError::PropertyMismatch);
            }
            if !(frame.offset.is_finite() && (0.0..=1.0).contains(&frame.offset)) || frame.offset < last {
                return Err(SpecError::OffsetsUnsorted);
            }
            last = frame.offset;
        }
        let ok = self.duration.is_finite()
            && self.duration >= 0.0
            && self.delay.is_finite()
            && self.end_delay.is_finite()
            && !self.iterations.is_nan()
            && self.iterations >= 0.0
            && self.iteration_start.is_finite()
            && self.iteration_start >= 0.0
            && self.playback_rate.is_finite()
            && self.current_time.is_finite();
        if ok { Ok(()) } else { Err(SpecError::BadTiming) }
    }

    fn active_duration(&self) -> f64 {
        if self.duration == 0.0 || self.iterations == 0.0 {
            return 0.0;
        }
        self.duration * self.iterations
    }

    /// Equal apart from the page's clock reading and pause state.
    pub fn same_effect(&self, other: &Self) -> bool {
        self.layer == other.layer
            && self.property == other.property
            && self.keyframes == other.keyframes
            && self.duration == other.duration
            && self.delay == other.delay
            && self.end_delay == other.end_delay
            && (self.iterations == other.iterations)
            && self.iteration_start == other.iteration_start
            && self.direction == other.direction
            && self.fill == other.fill
            && self.playback_rate == other.playback_rate
            && self.easing == other.easing
            && self.composite == other.composite
            && self.order == other.order
            && self.timeline == other.timeline
    }

    /// Total end time on the animation's own clock.
    pub fn end_time(&self) -> f64 {
        let active = self.active_duration();
        if active.is_infinite() {
            f64::INFINITY
        } else {
            (self.delay + active + self.end_delay).max(0.0)
        }
    }

    /// Sample at `local_time` (animation time, already scaled by the playback rate).
    /// `None` means the animation has no effect at that time.
    pub fn sample(&self, local_time: f64) -> Option<Sample> {
        let active = self.active_duration();
        let before_end = self.delay;
        let after_start = self.delay + active;
        let phase;
        let active_time;
        if local_time < before_end {
            phase = Phase::Before;
            if !matches!(self.fill, Fill::Backwards | Fill::Both) {
                return None;
            }
            active_time = 0.0;
        } else if local_time >= after_start && !active.is_infinite() {
            phase = Phase::After;
            if !matches!(self.fill, Fill::Forwards | Fill::Both) {
                return None;
            }
            active_time = active;
        } else {
            phase = Phase::Active;
            active_time = local_time - self.delay;
        }
        let scaled = if self.duration == 0.0 {
            0.0
        } else {
            active_time / self.duration + self.iteration_start
        };
        let (mut iteration, mut progress) = if self.duration == 0.0 {
            // A zero-length effect is at its end in the active and after phases.
            let end = matches!(phase, Phase::After | Phase::Active);
            (0.0, if end { 1.0 } else { 0.0 })
        } else {
            let mut iteration = scaled.floor();
            let mut progress = scaled - iteration;
            // At the exact end of the active duration the last iteration is complete, not the next one's start.
            if matches!(phase, Phase::After) && progress == 0.0 && scaled > 0.0 && self.iterations > 0.0 {
                iteration -= 1.0;
                progress = 1.0;
            }
            (iteration, progress)
        };
        if iteration < 0.0 {
            iteration = 0.0;
        }
        let reverse = match self.direction {
            Direction::Normal => false,
            Direction::Reverse => true,
            Direction::Alternate => iteration % 2.0 == 1.0,
            Direction::AlternateReverse => iteration % 2.0 == 0.0,
        };
        if reverse {
            progress = 1.0 - progress;
        }
        let progress = self.easing.apply(progress).clamp(-1.0, 2.0);
        Some(Sample { progress, phase })
    }

    /// The animated value at an iteration progress.
    pub fn value_at(&self, progress: f64) -> Option<Animated> {
        let frames = &self.keyframes;
        let first = frames.first()?;
        let last = frames.last()?;
        let p = progress as f32;
        // Find the surrounding pair.
        let (a, b, local) = if p <= first.offset {
            (first, frames.get(1)?, 0.0)
        } else if p >= last.offset {
            (&frames[frames.len() - 2], last, 1.0)
        } else {
            let mut pair = (first, frames.get(1)?, 0.0);
            for window in frames.windows(2) {
                if p >= window[0].offset && p <= window[1].offset {
                    let span = window[1].offset - window[0].offset;
                    let raw = if span <= 0.0 { 1.0 } else { f64::from((p - window[0].offset) / span) };
                    pair = (&window[0], &window[1], raw);
                    break;
                }
            }
            pair
        };
        // Overshooting easings (progress outside 0..1) extrapolate between the pair.
        let eased = if (p <= first.offset || p >= last.offset) && !(0.0..=1.0).contains(&progress) {
            progress
        } else {
            a.easing.apply(local)
        };
        let t = eased as f32;
        match (&a.value, &b.value) {
            (Value::Transform(from), Value::Transform(to)) => Some(Animated::Transform(from.interpolate(to, t))),
            (Value::Opacity(from), Value::Opacity(to)) => {
                Some(Animated::Opacity((from + (to - from) * t).clamp(0.0, 1.0)))
            }
            _ => None,
        }
    }

    /// Largest scale any keyframe applies, so raster can be made once at the
    /// resolution the animation needs.
    pub fn max_scale(&self) -> f32 {
        let mut max = 1.0f32;
        for frame in &self.keyframes {
            if let Value::Transform(list) = &frame.value {
                let m = list.to_transform();
                let sx = (m.a * m.a + m.b * m.b).sqrt();
                let sy = (m.c * m.c + m.d * m.d).sqrt();
                max = max.max(sx).max(sy);
            }
        }
        max
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Before,
    Active,
    After,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub progress: f64,
    pub phase: Phase,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Animated {
    Transform(Transform),
    Opacity(f32),
}

/// Commands from the page thread. The page decides what animates; the
/// compositor only ticks it.
#[derive(Clone, Debug, PartialEq)]
pub enum AnimationCommand {
    /// Starts or replaces the animation with this id.
    Start(AnimationSpec),
    Pause { id: u64, current_time: f64 },
    Resume { id: u64 },
    SetPlaybackRate { id: u64, rate: f64, current_time: f64 },
    /// Moves the animation's clock (Web Animations `currentTime = x`).
    Seek { id: u64, current_time: f64 },
    Cancel { id: u64 },
    /// The full set of animations the page wants now. New ids start, ids
    /// that are gone are canceled, a changed animation restarts; an unchanged
    /// one keeps running on the compositor's clock (only a pause or resume
    /// is taken from the page).
    Sync(Vec<AnimationSpec>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationEventKind {
    /// First frame the animation had an effect.
    Started,
    Finished,
    Canceled,
    /// An iteration boundary was crossed (`animationiteration`).
    Iteration,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimationEvent {
    pub id: u64,
    pub layer: LayerId,
    pub kind: AnimationEventKind,
    /// The animation's current time on the compositor clock when it happened.
    pub current_time: f64,
}

/// What the compositor currently shows for one layer because of animations.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AnimatedState {
    pub transform: Option<Transform>,
    pub opacity: Option<f32>,
}

struct Running {
    spec: AnimationSpec,
    /// Compositor timeline time at which the animation's clock read zero.
    start: f64,
    /// While paused, the animation clock reading.
    held: Option<f64>,
    started_event: bool,
    finished_event: bool,
    last_iteration: i64,
}

impl Running {
    fn local_time(&self, now: f64) -> f64 {
        match self.held {
            Some(held) => held,
            None => (now - self.start) * self.spec.playback_rate,
        }
    }

    fn local_time_with(&self, now: f64, scroll: &dyn Fn(LayerId) -> Option<crate::geometry::Point>) -> f64 {
        match (&self.spec.timeline, self.held) {
            (Some(timeline), None) => scroll(timeline.source).map_or(0.0, |offset| timeline.local_time(offset)),
            _ => self.local_time(now),
        }
    }
}

/// All animations of one compositor. Time is seconds on the compositor's own
/// monotonic timeline.
#[derive(Default)]
pub struct AnimationHost {
    running: Vec<Running>,
}

impl AnimationHost {
    pub fn is_empty(&self) -> bool {
        self.running.is_empty()
    }

    /// True while something changes from frame to frame.
    pub fn is_ticking(&self) -> bool {
        self.running.iter().any(|r| r.held.is_none() && r.spec.timeline.is_none())
    }

    /// Whether any animation follows a scroller (frames are needed when it moves).
    pub fn follows_scroll(&self) -> bool {
        self.running.iter().any(|r| r.spec.timeline.is_some())
    }

    pub fn animates(&self, layer: LayerId) -> bool {
        self.running.iter().any(|r| r.spec.layer == layer)
    }

    /// Largest raster scale an animation on `layer` needs, if any animates it.
    pub fn max_scale(&self, layer: LayerId) -> Option<f32> {
        self.running
            .iter()
            .filter(|r| r.spec.layer == layer && r.spec.property == Property::Transform)
            .map(|r| r.spec.max_scale())
            .reduce(f32::max)
    }

    pub fn apply(&mut self, command: AnimationCommand, now: f64, events: &mut Vec<AnimationEvent>) {
        match command {
            AnimationCommand::Start(spec) => {
                if spec.validate().is_err() {
                    return;
                }
                self.running.retain(|r| r.spec.id != spec.id);
                let rate = if spec.playback_rate == 0.0 { 1.0 } else { spec.playback_rate };
                let held = spec.paused.then_some(spec.current_time);
                let start = now - spec.current_time / rate;
                self.running.push(Running {
                    last_iteration: -1,
                    start,
                    held,
                    started_event: false,
                    finished_event: false,
                    spec,
                });
            }
            AnimationCommand::Pause { id, current_time } => {
                if let Some(r) = self.running.iter_mut().find(|r| r.spec.id == id) {
                    r.held = Some(current_time);
                }
            }
            AnimationCommand::Resume { id } => {
                if let Some(r) = self.running.iter_mut().find(|r| r.spec.id == id)
                    && let Some(held) = r.held.take()
                {
                    let rate = if r.spec.playback_rate == 0.0 { 1.0 } else { r.spec.playback_rate };
                    r.start = now - held / rate;
                }
            }
            AnimationCommand::SetPlaybackRate { id, rate, current_time } => {
                if let Some(r) = self.running.iter_mut().find(|r| r.spec.id == id) {
                    r.spec.playback_rate = rate;
                    if r.held.is_some() {
                        r.held = Some(current_time);
                    } else if rate != 0.0 {
                        r.start = now - current_time / rate;
                    }
                }
            }
            AnimationCommand::Seek { id, current_time } => {
                if let Some(r) = self.running.iter_mut().find(|r| r.spec.id == id) {
                    if r.held.is_some() {
                        r.held = Some(current_time);
                    } else {
                        let rate = if r.spec.playback_rate == 0.0 { 1.0 } else { r.spec.playback_rate };
                        r.start = now - current_time / rate;
                    }
                    r.finished_event = false;
                }
            }
            AnimationCommand::Sync(specs) => {
                let wanted: std::collections::HashSet<u64> = specs.iter().map(|spec| spec.id).collect();
                let gone: Vec<u64> = self
                    .running
                    .iter()
                    .map(|running| running.spec.id)
                    .filter(|id| !wanted.contains(id))
                    .collect();
                for id in gone {
                    self.apply(AnimationCommand::Cancel { id }, now, events);
                }
                for spec in specs {
                    let existing = self
                        .running
                        .iter()
                        .find(|running| running.spec.id == spec.id)
                        .map(|running| (running.spec.same_effect(&spec), running.held.is_some()));
                    match existing {
                        Some((true, paused)) => {
                            if spec.paused && !paused {
                                self.apply(
                                    AnimationCommand::Pause { id: spec.id, current_time: spec.current_time },
                                    now,
                                    events,
                                );
                            } else if !spec.paused && paused {
                                self.apply(AnimationCommand::Seek { id: spec.id, current_time: spec.current_time }, now, events);
                                self.apply(AnimationCommand::Resume { id: spec.id }, now, events);
                            }
                        }
                        _ => self.apply(AnimationCommand::Start(spec), now, events),
                    }
                }
            }
            AnimationCommand::Cancel { id } => {
                if let Some(index) = self.running.iter().position(|r| r.spec.id == id) {
                    let r = self.running.remove(index);
                    events.push(AnimationEvent {
                        id,
                        layer: r.spec.layer,
                        kind: AnimationEventKind::Canceled,
                        current_time: r.local_time(now),
                    });
                }
            }
        }
    }

    /// Drops every animation of layers that no longer exist, reporting them as canceled.
    pub fn retain_layers(&mut self, exists: impl Fn(LayerId) -> bool, now: f64, events: &mut Vec<AnimationEvent>) {
        self.running.retain(|r| {
            let keep = exists(r.spec.layer);
            if !keep {
                events.push(AnimationEvent {
                    id: r.spec.id,
                    layer: r.spec.layer,
                    kind: AnimationEventKind::Canceled,
                    current_time: r.local_time(now),
                });
            }
            keep
        });
    }

    pub fn clear(&mut self, now: f64, events: &mut Vec<AnimationEvent>) {
        self.retain_layers(|_| false, now, events);
    }

    /// Computes the animated value of every animated layer at `now` and emits
    /// start, iteration and finish events. A finished animation without a
    /// forwards fill is removed after the frame that reports it.
    pub fn tick(
        &mut self,
        now: f64,
        out: &mut std::collections::HashMap<LayerId, AnimatedState>,
        events: &mut Vec<AnimationEvent>,
    ) {
        self.tick_with_scroll(now, &|_| None, out, events);
    }

    /// Like `tick`; scroll-driven animations read their scroller's offset.
    pub fn tick_with_scroll(
        &mut self,
        now: f64,
        scroll: &dyn Fn(LayerId) -> Option<crate::geometry::Point>,
        out: &mut std::collections::HashMap<LayerId, AnimatedState>,
        events: &mut Vec<AnimationEvent>,
    ) {
        self.tick_with_base(now, scroll, &|_| (Transform::IDENTITY, 1.0), out, events);
    }

    /// Like `tick_with_scroll`; `base` gives a layer's committed transform and
    /// opacity, which an `Add` or `Accumulate` effect with nothing below it
    /// composes with. Effects on one (layer, property) are combined in
    /// ascending `order`.
    pub fn tick_with_base(
        &mut self,
        now: f64,
        scroll: &dyn Fn(LayerId) -> Option<crate::geometry::Point>,
        base: &dyn Fn(LayerId) -> (Transform, f32),
        out: &mut std::collections::HashMap<LayerId, AnimatedState>,
        events: &mut Vec<AnimationEvent>,
    ) {
        out.clear();
        let mut contributions: Vec<(LayerId, u32, u64, Composite, Animated)> = Vec::new();
        let mut finished: Vec<u64> = Vec::new();
        for r in &mut self.running {
            let local = r.local_time_with(now, scroll);
            let sample = r.spec.sample(local);
            if let Some(sample) = sample {
                if !r.started_event && !matches!(sample.phase, Phase::Before) {
                    r.started_event = true;
                    events.push(AnimationEvent {
                        id: r.spec.id,
                        layer: r.spec.layer,
                        kind: AnimationEventKind::Started,
                        current_time: local,
                    });
                }
                if r.spec.duration > 0.0 && matches!(sample.phase, Phase::Active) {
                    let iteration = ((local - r.spec.delay) / r.spec.duration + r.spec.iteration_start).floor() as i64;
                    if iteration > r.last_iteration && r.last_iteration >= 0 {
                        events.push(AnimationEvent {
                            id: r.spec.id,
                            layer: r.spec.layer,
                            kind: AnimationEventKind::Iteration,
                            current_time: local,
                        });
                    }
                    r.last_iteration = iteration.max(r.last_iteration);
                }
                if let Some(value) = r.spec.value_at(sample.progress) {
                    contributions.push((r.spec.layer, r.spec.order, r.spec.id, r.spec.composite, value));
                }
            }
            let rate = r.spec.playback_rate;
            // A scroll-driven animation never finishes on its own: scrolling back replays it.
            let done = r.spec.timeline.is_none()
                && if rate >= 0.0 { local >= r.spec.end_time() } else { local <= 0.0 };
            if done && r.held.is_none() && !r.finished_event {
                r.finished_event = true;
                events.push(AnimationEvent {
                    id: r.spec.id,
                    layer: r.spec.layer,
                    kind: AnimationEventKind::Finished,
                    current_time: local,
                });
                if !matches!(r.spec.fill, Fill::Forwards | Fill::Both) {
                    finished.push(r.spec.id);
                }
            }
        }
        fold_effects(contributions, base, out);
        // A finished animation with no fill had its last effect in this frame's
        // sample (it was filtered above when after the end); drop it now.
        self.running.retain(|r| !finished.contains(&r.spec.id));
    }
}

/// Combines the effects of each (layer, property) in composite order: replace
/// overwrites, add and accumulate compose with what is below (the layer's
/// committed value when nothing is).
fn fold_effects(
    mut contributions: Vec<(LayerId, u32, u64, Composite, Animated)>,
    base: &dyn Fn(LayerId) -> (Transform, f32),
    out: &mut std::collections::HashMap<LayerId, AnimatedState>,
) {
    contributions.sort_by_key(|(layer, order, id, ..)| (layer.0, *order, *id));
    for (layer, _, _, composite, value) in contributions {
        let state = out.entry(layer).or_default();
        match value {
            Animated::Transform(effect) => {
                let below = state.transform.unwrap_or_else(|| base(layer).0);
                state.transform = Some(match composite {
                    Composite::Replace => effect,
                    Composite::Add => below.after(&effect),
                    Composite::Accumulate => accumulate_transforms(below, effect),
                });
            }
            Animated::Opacity(effect) => {
                let below = state.opacity.unwrap_or_else(|| base(layer).1);
                state.opacity = Some(match composite {
                    Composite::Replace => effect,
                    Composite::Add | Composite::Accumulate => (below + effect).clamp(0.0, 1.0),
                });
            }
        }
    }
}

/// Accumulates two 2D transforms the way matching transform functions
/// accumulate: translations and skews add, rotation angles add, scale factors
/// add their distance from 1. The linear part is split as
/// `R(theta) * [[sx, k], [0, sy]]`.
fn accumulate_transforms(below: Transform, effect: Transform) -> Transform {
    fn decompose(m: &Transform) -> Option<(f32, f32, f32, f32)> {
        let sx = (m.a * m.a + m.b * m.b).sqrt();
        if sx < 1e-9 {
            return None;
        }
        let theta = m.b.atan2(m.a);
        let (sin, cos) = theta.sin_cos();
        let k = cos * m.c + sin * m.d;
        let sy = -sin * m.c + cos * m.d;
        Some((theta, sx, sy, k))
    }
    let (Some((t1, x1, y1, k1)), Some((t2, x2, y2, k2))) = (decompose(&below), decompose(&effect)) else {
        return below.after(&effect);
    };
    let theta = t1 + t2;
    let (sx, sy, k) = (x1 + x2 - 1.0, y1 + y2 - 1.0, k1 + k2);
    let (sin, cos) = theta.sin_cos();
    Transform {
        a: cos * sx,
        b: sin * sx,
        c: cos * k - sin * sy,
        d: sin * k + cos * sy,
        e: below.e + effect.e,
        f: below.f + effect.f,
    }
}

// ---- wire ----

impl Wire for Easing {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Linear => {
                out.u8(0);
            }
            Self::CubicBezier { x1, y1, x2, y2 } => {
                out.u8(1);
                for v in [x1, y1, x2, y2] {
                    wire_f32(out, *v);
                }
            }
            Self::Steps { count, jump } => {
                out.u8(2).u32(*count);
                out.u8(match jump {
                    StepJump::Start => 0,
                    StepJump::End => 1,
                    StepJump::Both => 2,
                    StepJump::None => 3,
                });
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Linear,
            1 => Self::CubicBezier {
                x1: read_f32(input)?,
                y1: read_f32(input)?,
                x2: read_f32(input)?,
                y2: read_f32(input)?,
            },
            2 => {
                let count = input.u32()?;
                let jump = match input.u8()? {
                    0 => StepJump::Start,
                    1 => StepJump::End,
                    2 => StepJump::Both,
                    3 => StepJump::None,
                    other => return Err(DecodeError::BadTag(other)),
                };
                Self::Steps { count, jump }
            }
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

impl Wire for TransformOp {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Translate(x, y) => {
                out.u8(0);
                wire_f32(out, *x);
                wire_f32(out, *y);
            }
            Self::Scale(x, y) => {
                out.u8(1);
                wire_f32(out, *x);
                wire_f32(out, *y);
            }
            Self::Rotate(r) => {
                out.u8(2);
                wire_f32(out, *r);
            }
            Self::Skew(x, y) => {
                out.u8(3);
                wire_f32(out, *x);
                wire_f32(out, *y);
            }
            Self::Matrix(m) => {
                out.u8(4);
                m.encode(out);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Translate(read_f32(input)?, read_f32(input)?),
            1 => Self::Scale(read_f32(input)?, read_f32(input)?),
            2 => Self::Rotate(read_f32(input)?),
            3 => Self::Skew(read_f32(input)?, read_f32(input)?),
            4 => Self::Matrix(Transform::decode(input)?),
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

impl Wire for Value {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Transform(list) => {
                out.u8(0);
                list.0.encode(out);
            }
            Self::Opacity(o) => {
                out.u8(1);
                wire_f32(out, *o);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => {
                let ops = Vec::<TransformOp>::decode(input)?;
                if ops.len() > 64 {
                    return Err(DecodeError::TooLong);
                }
                Self::Transform(TransformList(ops))
            }
            1 => Self::Opacity(read_f32(input)?),
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

impl Wire for Keyframe {
    fn encode(&self, out: &mut Encoder) {
        wire_f32(out, self.offset);
        self.value.encode(out);
        self.easing.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self { offset: read_f32(input)?, value: Value::decode(input)?, easing: Easing::decode(input)? })
    }
}

fn put_f64_inf(out: &mut Encoder, v: f64) {
    out.f64(v);
}

fn get_f64_non_nan(input: &mut Decoder<'_>) -> Result<f64, DecodeError> {
    let v = input.f64()?;
    if v.is_nan() { Err(DecodeError::BadTag(0xff)) } else { Ok(v) }
}

impl Wire for AnimationSpec {
    fn encode(&self, out: &mut Encoder) {
        out.u64(self.id);
        self.layer.encode(out);
        out.u8(match self.property {
            Property::Transform => 0,
            Property::Opacity => 1,
        });
        self.keyframes.encode(out);
        for v in [self.duration, self.delay, self.end_delay, self.iterations, self.iteration_start] {
            put_f64_inf(out, v);
        }
        out.u8(match self.direction {
            Direction::Normal => 0,
            Direction::Reverse => 1,
            Direction::Alternate => 2,
            Direction::AlternateReverse => 3,
        });
        out.u8(match self.fill {
            Fill::None => 0,
            Fill::Forwards => 1,
            Fill::Backwards => 2,
            Fill::Both => 3,
        });
        out.f64(self.playback_rate);
        self.easing.encode(out);
        out.f64(self.current_time);
        out.bool(self.paused);
        out.u8(match self.composite {
            Composite::Replace => 0,
            Composite::Add => 1,
            Composite::Accumulate => 2,
        });
        out.u32(self.order);
        match &self.timeline {
            None => {
                out.u8(0);
            }
            Some(timeline) => {
                out.u8(1);
                timeline.source.encode(out);
                out.bool(timeline.vertical);
                wire_f32(out, timeline.start);
                wire_f32(out, timeline.end);
                out.f64(timeline.scale);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        let id = input.u64()?;
        let layer = LayerId::decode(input)?;
        let property = match input.u8()? {
            0 => Property::Transform,
            1 => Property::Opacity,
            other => return Err(DecodeError::BadTag(other)),
        };
        let keyframes = Vec::<Keyframe>::decode(input)?;
        if keyframes.len() > 256 {
            return Err(DecodeError::TooLong);
        }
        let duration = get_f64_non_nan(input)?;
        let delay = get_f64_non_nan(input)?;
        let end_delay = get_f64_non_nan(input)?;
        let iterations = get_f64_non_nan(input)?;
        let iteration_start = get_f64_non_nan(input)?;
        let direction = match input.u8()? {
            0 => Direction::Normal,
            1 => Direction::Reverse,
            2 => Direction::Alternate,
            3 => Direction::AlternateReverse,
            other => return Err(DecodeError::BadTag(other)),
        };
        let fill = match input.u8()? {
            0 => Fill::None,
            1 => Fill::Forwards,
            2 => Fill::Backwards,
            3 => Fill::Both,
            other => return Err(DecodeError::BadTag(other)),
        };
        Ok(Self {
            id,
            layer,
            property,
            keyframes,
            duration,
            delay,
            end_delay,
            iterations,
            iteration_start,
            direction,
            fill,
            playback_rate: get_f64_non_nan(input)?,
            easing: Easing::decode(input)?,
            current_time: get_f64_non_nan(input)?,
            paused: input.bool()?,
            composite: match input.u8()? {
                0 => Composite::Replace,
                1 => Composite::Add,
                2 => Composite::Accumulate,
                other => return Err(DecodeError::BadTag(other)),
            },
            order: input.u32()?,
            timeline: match input.u8()? {
                0 => None,
                1 => Some(ScrollTimeline {
                    source: LayerId::decode(input)?,
                    vertical: input.bool()?,
                    start: read_f32(input)?,
                    end: read_f32(input)?,
                    scale: get_f64_non_nan(input)?,
                }),
                other => return Err(DecodeError::BadTag(other)),
            },
        })
    }
}

impl Wire for AnimationCommand {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Start(spec) => {
                out.u8(0);
                spec.encode(out);
            }
            Self::Pause { id, current_time } => {
                out.u8(1).u64(*id).f64(*current_time);
            }
            Self::Resume { id } => {
                out.u8(2).u64(*id);
            }
            Self::SetPlaybackRate { id, rate, current_time } => {
                out.u8(3).u64(*id).f64(*rate).f64(*current_time);
            }
            Self::Seek { id, current_time } => {
                out.u8(4).u64(*id).f64(*current_time);
            }
            Self::Cancel { id } => {
                out.u8(5).u64(*id);
            }
            Self::Sync(specs) => {
                out.u8(6);
                specs.encode(out);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Start(AnimationSpec::decode(input)?),
            1 => Self::Pause { id: input.u64()?, current_time: get_f64_non_nan(input)? },
            2 => Self::Resume { id: input.u64()? },
            3 => Self::SetPlaybackRate {
                id: input.u64()?,
                rate: get_f64_non_nan(input)?,
                current_time: get_f64_non_nan(input)?,
            },
            4 => Self::Seek { id: input.u64()?, current_time: get_f64_non_nan(input)? },
            5 => Self::Cancel { id: input.u64()? },
            6 => {
                let specs = Vec::<AnimationSpec>::decode(input)?;
                if specs.len() > 1024 {
                    return Err(DecodeError::TooLong);
                }
                Self::Sync(specs)
            }
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

impl Wire for AnimationEvent {
    fn encode(&self, out: &mut Encoder) {
        out.u64(self.id);
        self.layer.encode(out);
        out.u8(match self.kind {
            AnimationEventKind::Started => 0,
            AnimationEventKind::Finished => 1,
            AnimationEventKind::Canceled => 2,
            AnimationEventKind::Iteration => 3,
        });
        out.f64(self.current_time);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            id: input.u64()?,
            layer: LayerId::decode(input)?,
            kind: match input.u8()? {
                0 => AnimationEventKind::Started,
                1 => AnimationEventKind::Finished,
                2 => AnimationEventKind::Canceled,
                3 => AnimationEventKind::Iteration,
                other => return Err(DecodeError::BadTag(other)),
            },
            current_time: input.f64()?,
        })
    }
}

#[allow(dead_code)]
fn _point_is_used(p: Point) -> Point {
    p
}
