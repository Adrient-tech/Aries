//! Smooth scrolling for scroll containers and the viewport.
//!
//! `SmoothWindowScroll` in `context_host/mod.rs` animates only the document
//! viewport and is started only when the script passes `behavior: "smooth"`.
//! This file adds what CSSOM View asks for beyond that:
//!
//! * `resolve_behavior` picks smooth or instant from the `behavior` option and
//!   the computed `scroll-behavior` of the scrolling box.
//! * `ScrollAnimations` keeps one animation per scroll container (keyed by
//!   the caller's node id), restarts it from the current position when a new
//!   scroll arrives, and cancels it when the user scrolls.
//!
//! The easing and duration are the ones `SmoothWindowScroll` uses (the reference engine's
//! smooth scroll model, BSD-2-Clause), so element and window scrolls feel the
//! same. Callers snap the target (`scroll_snap::SnapSolver`) before starting,
//! so the animation ends on the snap position.

#![allow(dead_code)]

use std::{
    collections::HashMap,
    hash::Hash,
    time::{Duration, Instant},
};

use super::{SmoothWindowScroll, cubic_bezier};

/// The `behavior` member of `ScrollOptions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestedBehavior {
    Auto,
    Instant,
    Smooth,
}

/// Decide whether a programmatic scroll animates. `css_smooth` is the computed
/// `scroll-behavior: smooth` of the scrolling box (the root element for the
/// viewport). An explicit `instant`/`smooth` option wins over the CSS value.
pub(crate) fn resolve_behavior(requested: RequestedBehavior, css_smooth: bool) -> bool {
    match requested {
        RequestedBehavior::Smooth => true,
        RequestedBehavior::Instant => false,
        RequestedBehavior::Auto => css_smooth,
    }
}

/// One running animation of a single scroll container.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SmoothScroll {
    pub(crate) from: (f64, f64),
    pub(crate) to: (f64, f64),
    pub(crate) start: Instant,
    pub(crate) duration: Duration,
}

impl SmoothScroll {
    pub(crate) fn new(from: (f64, f64), to: (f64, f64), now: Instant) -> Self {
        Self {
            from,
            to,
            start: now,
            duration: SmoothWindowScroll::duration_for(from, to),
        }
    }

    /// Position at `now`, and whether the animation has finished.
    pub(crate) fn position(&self, now: Instant) -> ((f64, f64), bool) {
        let elapsed = now.saturating_duration_since(self.start).as_secs_f64();
        let t = (elapsed / self.duration.as_secs_f64().max(0.001)).clamp(0.0, 1.0);
        let eased = cubic_bezier(0.4, 0.0, 0.0, 1.0, t);
        let lerp = |a: f64, b: f64| a + (b - a) * eased;
        (
            (lerp(self.from.0, self.to.0), lerp(self.from.1, self.to.1)),
            t >= 1.0,
        )
    }
}

/// What one frame of animation produced for a container.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollFrame<K> {
    pub(crate) key: K,
    pub(crate) position: (f64, f64),
    /// The animation ended on this frame: the caller queues `scrollend`.
    pub(crate) finished: bool,
}

/// Running smooth scrolls of scroll containers other than the viewport.
pub(crate) struct ScrollAnimations<K> {
    running: HashMap<K, SmoothScroll>,
}

impl<K> Default for ScrollAnimations<K> {
    fn default() -> Self {
        Self {
            running: HashMap::new(),
        }
    }
}

impl<K: Copy + Eq + Hash> ScrollAnimations<K> {
    pub(crate) fn is_active(&self) -> bool {
        !self.running.is_empty()
    }

    pub(crate) fn is_scrolling(&self, key: K) -> bool {
        self.running.contains_key(&key)
    }

    /// Final position of a running animation (a scroll that is retargeted
    /// by `scrollBy` adds to this, not to the current position).
    pub(crate) fn destination(&self, key: K) -> Option<(f64, f64)> {
        self.running.get(&key).map(|scroll| scroll.to)
    }

    /// Start (or restart from the current position) a smooth scroll. Returns
    /// false when the move is under a pixel, so the caller scrolls instantly
    /// and does not wait for frames.
    pub(crate) fn start(&mut self, key: K, from: (f64, f64), to: (f64, f64), now: Instant) -> bool {
        let distance = ((to.0 - from.0).powi(2) + (to.1 - from.1).powi(2)).sqrt();
        if !distance.is_finite() || distance < 1.0 {
            self.running.remove(&key);
            return false;
        }
        self.running.insert(key, SmoothScroll::new(from, to, now));
        true
    }

    /// Stop an animation without finishing it: the user wheeled, dragged the
    /// scrollbar or pressed a key, or a new instant scroll replaced it.
    pub(crate) fn cancel(&mut self, key: K) -> bool {
        self.running.remove(&key).is_some()
    }

    pub(crate) fn cancel_all(&mut self) {
        self.running.clear();
    }

    /// Advance every animation to `now`.
    pub(crate) fn step(&mut self, now: Instant) -> Vec<ScrollFrame<K>> {
        let mut frames = Vec::with_capacity(self.running.len());
        self.running.retain(|&key, scroll| {
            let (position, finished) = scroll.position(now);
            frames.push(ScrollFrame {
                key,
                // Land exactly on the target (and so on the snap position).
                position: if finished { scroll.to } else { position },
                finished,
            });
            !finished
        });
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_behavior_beats_css() {
        assert!(resolve_behavior(RequestedBehavior::Auto, true));
        assert!(!resolve_behavior(RequestedBehavior::Auto, false));
        assert!(!resolve_behavior(RequestedBehavior::Instant, true));
        assert!(resolve_behavior(RequestedBehavior::Smooth, false));
    }

    #[test]
    fn animation_lands_on_target_and_reports_end() {
        let mut animations = ScrollAnimations::<u32>::default();
        let t0 = Instant::now();
        assert!(animations.start(7, (0.0, 0.0), (0.0, 400.0), t0));
        assert_eq!(animations.destination(7), Some((0.0, 400.0)));
        let mid = animations.step(t0 + Duration::from_millis(10));
        assert_eq!(mid.len(), 1);
        assert!(!mid[0].finished);
        let end = animations.step(t0 + Duration::from_secs(5));
        assert!(end[0].finished);
        assert_eq!(end[0].position, (0.0, 400.0));
        assert!(!animations.is_active());
    }

    #[test]
    fn tiny_moves_are_instant() {
        let mut animations = ScrollAnimations::<u32>::default();
        assert!(!animations.start(1, (0.0, 0.0), (0.0, 0.4), Instant::now()));
        assert!(!animations.is_active());
    }
}
