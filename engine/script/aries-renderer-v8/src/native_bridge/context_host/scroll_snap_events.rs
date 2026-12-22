//! `scrollsnapchanging` and `scrollsnapchange` bookkeeping (CSS Scroll Snap 2).
//!
//! One `SnapEventTracker` per snap container (document viewport or element).
//! It only decides when an event is due and what it carries; the host turns a
//! `SnapEventDue` into a `SnapEvent` object (`snapTargetBlock`,
//! `snapTargetInline`) and queues it with the container's `scroll` and
//! `scrollend` entries in `RealtimeRenderingEvents`.
//!
//! * `scrollsnapchanging` fires while a scroll is in progress, when the snap
//!   position the scroll would settle on changes (and differs from the
//!   settled one). It does not fire for scrolls that end on the same target.
//! * `scrollsnapchange` fires once when the scroll ends (before `scrollend`)
//!   if the settled snap target differs from the one last reported.
//!
//! Targets are the area ids from `aries_layout`'s `SnapSolver` mapped by the
//! caller to node handles; `None` on an axis means no snap target there.

#![allow(dead_code)]

/// Snap targets on the two axes of a container. In a horizontal writing mode
/// `block` is the vertical axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SnapTargets<T> {
    pub(crate) block: Option<T>,
    pub(crate) inline: Option<T>,
}

impl<T> Default for SnapTargets<T> {
    fn default() -> Self {
        Self {
            block: None,
            inline: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SnapEventKind {
    Changing,
    Change,
}

impl SnapEventKind {
    pub(crate) fn event_type(self) -> &'static str {
        match self {
            Self::Changing => "scrollsnapchanging",
            Self::Change => "scrollsnapchange",
        }
    }
}

/// An event the host must dispatch at the container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SnapEventDue<T> {
    pub(crate) kind: SnapEventKind,
    pub(crate) targets: SnapTargets<T>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SnapEventTracker<T> {
    /// Targets reported by the last `scrollsnapchange` (or the first layout).
    settled: SnapTargets<T>,
    /// Targets reported by the last `scrollsnapchanging` in this scroll.
    pending: Option<SnapTargets<T>>,
    /// The tracker has seen a first layout: the initial position is not a
    /// change.
    primed: bool,
}

impl<T> Default for SnapEventTracker<T> {
    fn default() -> Self {
        Self {
            settled: SnapTargets::default(),
            pending: None,
            primed: false,
        }
    }
}

impl<T: Copy + Eq> SnapEventTracker<T> {
    /// Record the targets at rest after layout without firing: a container
    /// that loads already on a snap position has not changed anything.
    pub(crate) fn prime(&mut self, at_rest: SnapTargets<T>) {
        if !self.primed {
            self.settled = at_rest;
            self.primed = true;
        }
    }

    /// The scroll position moved. `would_snap_to` is where it would settle
    /// now (`SnapSolver::areas_at` of the snapped offset). Returns an event
    /// when that differs from the last announced target.
    pub(crate) fn scroll_in_progress(
        &mut self,
        would_snap_to: SnapTargets<T>,
    ) -> Option<SnapEventDue<T>> {
        let announced = self.pending.unwrap_or(self.settled);
        if would_snap_to == announced {
            return None;
        }
        self.pending = Some(would_snap_to);
        Some(SnapEventDue {
            kind: SnapEventKind::Changing,
            targets: would_snap_to,
        })
    }

    /// The scroll ended (the `scrollend` entry is being queued). `settled_on`
    /// is the snap target at the final position.
    pub(crate) fn scroll_ended(&mut self, settled_on: SnapTargets<T>) -> Option<SnapEventDue<T>> {
        self.pending = None;
        if !self.primed {
            self.primed = true;
            self.settled = settled_on;
            return None;
        }
        if settled_on == self.settled {
            return None;
        }
        self.settled = settled_on;
        Some(SnapEventDue {
            kind: SnapEventKind::Change,
            targets: settled_on,
        })
    }

    /// A layout change re-snapped the container (resize, content change):
    /// the settled target moved without a user scroll. Reports a
    /// `scrollsnapchange` when it differs.
    pub(crate) fn resnapped(&mut self, settled_on: SnapTargets<T>) -> Option<SnapEventDue<T>> {
        self.scroll_ended(settled_on)
    }

    /// The container no longer snaps (`scroll-snap-type: none`, removed).
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(block: u32) -> SnapTargets<u32> {
        SnapTargets {
            block: Some(block),
            inline: None,
        }
    }

    #[test]
    fn initial_position_is_not_a_change() {
        let mut tracker = SnapEventTracker::default();
        tracker.prime(at(0));
        assert_eq!(tracker.scroll_ended(at(0)), None);
    }

    #[test]
    fn changing_fires_once_per_new_target_then_change_at_end() {
        let mut tracker = SnapEventTracker::default();
        tracker.prime(at(0));
        assert_eq!(tracker.scroll_in_progress(at(0)), None);
        let due = tracker.scroll_in_progress(at(1)).unwrap();
        assert_eq!(due.kind, SnapEventKind::Changing);
        assert_eq!(tracker.scroll_in_progress(at(1)), None);
        let due = tracker.scroll_ended(at(1)).unwrap();
        assert_eq!(due.kind, SnapEventKind::Change);
        assert_eq!(due.targets, at(1));
        assert_eq!(tracker.scroll_ended(at(1)), None);
    }

    #[test]
    fn scrolling_back_to_settled_target_reports_changing() {
        let mut tracker = SnapEventTracker::default();
        tracker.prime(at(0));
        tracker.scroll_in_progress(at(1));
        let due = tracker.scroll_in_progress(at(0)).unwrap();
        assert_eq!(due.targets, at(0));
        assert_eq!(tracker.scroll_ended(at(0)), None);
    }
}
