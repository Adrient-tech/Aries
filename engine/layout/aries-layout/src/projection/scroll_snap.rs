//! CSS Scroll Snap Module Level 1 position solver.
//!
//! This file only does arithmetic. The caller (layout projection or the
//! script host) collects one `SnapContainer` per scroll container with
//! `scroll-snap-type` other than `none`, and one `SnapArea` per descendant with
//! a `scroll-snap-align` other than `none`, then asks this module where a
//! scroll should end:
//!
//! * `snap_for_end_position`: wheel/touch/scrollbar scrolls and
//!   `scrollTo`/`scrollBy`/`scrollIntoView` (the offset the scroll would
//!   have ended on without snapping).
//! * `snap_for_direction`: a step of known direction, no known end (home/end).
//! * `snap_for_end_and_direction`: keyboard arrows, page up/down, wheel line
//!   steps (end position and direction are both known).
//! * `resnap`: after layout, resize, or snap style changes.
//!
//! Positions are scroll offsets in layout (unzoomed) pixels, the same space as
//! `LayoutScrollExtent::applied_offset`. Areas are rectangles in the scroll
//! container's scrollable content space (offset zero origin), already grown by
//! `scroll-margin`.
//!
//! The model follows the spec and the shape of the reference engine's scroll snapping
//! (BSD-2-Clause, LibCompositing/Rust/scrolling). No the reference engine code is copied.

#![allow(dead_code)]

/// Axis part of `scroll-snap-type`, already resolved against writing mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SnapAxes {
    pub(crate) x: bool,
    pub(crate) y: bool,
}

impl SnapAxes {
    pub(crate) const NONE: Self = Self { x: false, y: false };

    /// Resolve `x | y | block | inline | both`. `horizontal_writing_mode` is
    /// true when the block axis is vertical (horizontal-tb), so `block` is Y.
    pub(crate) fn resolve(keyword: SnapAxisKeyword, horizontal_writing_mode: bool) -> Self {
        let (block_is_y, inline_is_x) = (horizontal_writing_mode, horizontal_writing_mode);
        match keyword {
            SnapAxisKeyword::X => Self { x: true, y: false },
            SnapAxisKeyword::Y => Self { x: false, y: true },
            SnapAxisKeyword::Both => Self { x: true, y: true },
            SnapAxisKeyword::Block => Self {
                x: !block_is_y,
                y: block_is_y,
            },
            SnapAxisKeyword::Inline => Self {
                x: inline_is_x,
                y: !inline_is_x,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SnapAxisKeyword {
    X,
    Y,
    Block,
    Inline,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SnapStrictness {
    /// `scroll-snap-type: none`.
    None,
    Mandatory,
    Proximity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SnapAlign {
    None,
    Start,
    Center,
    End,
}

/// Physical insets from `scroll-padding`, resolved to pixels (percentages are
/// of the scrollport, resolved by the caller; `auto` is zero).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SnapInsets {
    pub(crate) top: f32,
    pub(crate) right: f32,
    pub(crate) bottom: f32,
    pub(crate) left: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SnapContainer {
    pub(crate) axes: SnapAxes,
    pub(crate) strictness: SnapStrictness,
    /// Scrollport size (the visible box without scrollbars).
    pub(crate) scrollport_width: f32,
    pub(crate) scrollport_height: f32,
    pub(crate) padding: SnapInsets,
    pub(crate) min_offset: (f32, f32),
    pub(crate) max_offset: (f32, f32),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SnapArea {
    /// Opaque id the caller maps back to a DOM node (for the snap events).
    pub(crate) id: u64,
    /// Border box plus `scroll-margin`, in scrollable content coordinates.
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) align_x: SnapAlign,
    pub(crate) align_y: SnapAlign,
    /// `scroll-snap-stop: always`.
    pub(crate) stop_always: bool,
}

/// One candidate scroll offset on one axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SnapPosition {
    pub(crate) offset: f32,
    pub(crate) area: u64,
    pub(crate) stop_always: bool,
}

/// Fraction of the snapport a proximity snap may travel. The spec leaves the
/// threshold to the user agent; this matches the common 1/3 choice.
const PROXIMITY_FRACTION: f32 = 0.3333;
/// Offsets closer than this count as the same position.
const EPSILON: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Axis {
    X,
    Y,
}

/// A solved container: per-axis sorted snap positions.
#[derive(Clone, Debug, Default)]
pub(crate) struct SnapSolver {
    strictness: Option<SnapStrictness>,
    x: Vec<SnapPosition>,
    y: Vec<SnapPosition>,
    range_x: (f32, f32),
    range_y: (f32, f32),
    port: (f32, f32),
}

/// Where a solve ended and which areas it landed on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SnapResult {
    pub(crate) offset: (f32, f32),
    pub(crate) area_x: Option<u64>,
    pub(crate) area_y: Option<u64>,
    /// True when the result differs from the requested end position.
    pub(crate) snapped: bool,
}

impl SnapSolver {
    pub(crate) fn new(container: &SnapContainer, areas: &[SnapArea]) -> Self {
        if container.strictness == SnapStrictness::None
            || (!container.axes.x && !container.axes.y)
        {
            return Self::default();
        }
        let pad = container.padding;
        // Snapport: the scrollport shrunk by scroll-padding.
        let snapport_w = (container.scrollport_width - pad.left - pad.right).max(0.0);
        let snapport_h = (container.scrollport_height - pad.top - pad.bottom).max(0.0);
        let (min_x, min_y) = container.min_offset;
        let (max_x, max_y) = container.max_offset;
        let mut x = Vec::new();
        let mut y = Vec::new();
        for area in areas {
            if container.axes.x {
                let target = match area.align_x {
                    SnapAlign::None => None,
                    SnapAlign::Start => Some(area.x - pad.left),
                    SnapAlign::Center => Some(area.x + area.width / 2.0 - pad.left - snapport_w / 2.0),
                    SnapAlign::End => Some(area.x + area.width - pad.left - snapport_w),
                };
                if let Some(offset) = target.filter(|offset| offset.is_finite()) {
                    x.push(SnapPosition {
                        offset: offset.clamp(min_x, max_x.max(min_x)),
                        area: area.id,
                        stop_always: area.stop_always,
                    });
                }
            }
            if container.axes.y {
                let target = match area.align_y {
                    SnapAlign::None => None,
                    SnapAlign::Start => Some(area.y - pad.top),
                    SnapAlign::Center => Some(area.y + area.height / 2.0 - pad.top - snapport_h / 2.0),
                    SnapAlign::End => Some(area.y + area.height - pad.top - snapport_h),
                };
                if let Some(offset) = target.filter(|offset| offset.is_finite()) {
                    y.push(SnapPosition {
                        offset: offset.clamp(min_y, max_y.max(min_y)),
                        area: area.id,
                        stop_always: area.stop_always,
                    });
                }
            }
        }
        x.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        y.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        Self {
            strictness: Some(container.strictness),
            x,
            y,
            range_x: (min_x, max_x),
            range_y: (min_y, max_y),
            port: (snapport_w, snapport_h),
        }
    }

    /// The snap positions per axis and the snapport, for the compositor,
    /// which snaps with the same positions and the same picking rules.
    pub(crate) fn export(&self) -> (bool, Vec<(f32, bool)>, Vec<(f32, bool)>, (f32, f32)) {
        let positions = |list: &[SnapPosition]| list.iter().map(|p| (p.offset, p.stop_always)).collect();
        (
            self.strictness == Some(SnapStrictness::Mandatory),
            positions(&self.x),
            positions(&self.y),
            self.port,
        )
    }

    /// No axis has a snap position: scrolling is never altered.
    pub(crate) fn is_empty(&self) -> bool {
        self.x.is_empty() && self.y.is_empty()
    }

    fn positions(&self, axis: Axis) -> &[SnapPosition] {
        match axis {
            Axis::X => &self.x,
            Axis::Y => &self.y,
        }
    }

    fn proximity_limit(&self, axis: Axis) -> f32 {
        let extent = match axis {
            Axis::X => self.port.0,
            Axis::Y => self.port.1,
        };
        extent * PROXIMITY_FRACTION
    }

    fn clamp(&self, axis: Axis, value: f32) -> f32 {
        let (min, max) = match axis {
            Axis::X => self.range_x,
            Axis::Y => self.range_y,
        };
        value.clamp(min, max.max(min))
    }

    /// Snap one axis to the nearest position to `end`. `start` is the offset
    /// the scroll began from (for `scroll-snap-stop: always`); `None` means
    /// there is no start to protect.
    fn pick_nearest(&self, axis: Axis, start: Option<f32>, end: f32) -> Option<SnapPosition> {
        let positions = self.positions(axis);
        if positions.is_empty() {
            return None;
        }
        // `always` stops: a scroll may not pass the first always-snap position
        // between start and end, so clip the end to it.
        let mut end = end;
        if let Some(start) = start {
            if let Some(stop) = first_always_stop(positions, start, end) {
                end = stop.offset;
            }
        }
        let best = positions
            .iter()
            .copied()
            .min_by(|a, b| (a.offset - end).abs().total_cmp(&(b.offset - end).abs()))?;
        match self.strictness {
            Some(SnapStrictness::Proximity) => {
                // A position closer than the limit wins; an `always` stop that
                // clipped the end always wins.
                let clipped = start.is_some_and(|s| (end - s).abs() > EPSILON && best.stop_always);
                ((best.offset - end).abs() <= self.proximity_limit(axis) || clipped)
                    .then_some(best)
            }
            _ => Some(best),
        }
    }

    /// Where a scroll that would end at `end` lands (wheel drag, scrollbar
    /// drag, `scrollTo`, `scrollIntoView`). `start` is the current offset.
    pub(crate) fn snap_for_end_position(&self, start: (f32, f32), end: (f32, f32)) -> SnapResult {
        let x = self.pick_nearest(Axis::X, Some(start.0), end.0);
        let y = self.pick_nearest(Axis::Y, Some(start.1), end.1);
        self.finish(end, x, y)
    }

    /// A scroll with a known direction and no known end (Home, End). The
    /// target is the next snap position beyond `from` in that direction.
    /// `direction` is the sign per axis: -1, 0 or 1.
    pub(crate) fn snap_for_direction(&self, from: (f32, f32), direction: (i8, i8)) -> SnapResult {
        let x = self.next_in_direction(Axis::X, from.0, direction.0);
        let y = self.next_in_direction(Axis::Y, from.1, direction.1);
        self.finish(from, x, y)
    }

    /// Keyboard arrows, page up/down: both the intended end position and the
    /// direction are known. The result is the snap position in the direction
    /// of the scroll nearest the intended end; when there is none, the scroll
    /// stays at the clamped intended end (proximity) or at the last position
    /// (mandatory).
    pub(crate) fn snap_for_end_and_direction(
        &self,
        from: (f32, f32),
        intended_end: (f32, f32),
    ) -> SnapResult {
        let pick = |axis: Axis, from: f32, end: f32| -> Option<SnapPosition> {
            let direction = (end - from).partial_cmp(&0.0).map_or(0, |ordering| ordering as i8);
            if direction == 0 {
                return self.pick_nearest(axis, Some(from), end);
            }
            let ahead: Vec<SnapPosition> = self
                .positions(axis)
                .iter()
                .copied()
                .filter(|p| {
                    if direction > 0 {
                        p.offset > from + EPSILON
                    } else {
                        p.offset < from - EPSILON
                    }
                })
                .collect();
            if ahead.is_empty() {
                // Nothing further in this direction: stay on the edge snap
                // position if mandatory, otherwise let the scroll run free.
                return match self.strictness {
                    Some(SnapStrictness::Mandatory) => self
                        .positions(axis)
                        .iter()
                        .copied()
                        .min_by(|a, b| (a.offset - from).abs().total_cmp(&(b.offset - from).abs())),
                    _ => None,
                };
            }
            let mut end = end;
            if let Some(stop) = first_always_stop(&ahead, from, end) {
                end = stop.offset;
            }
            let best = ahead
                .iter()
                .copied()
                .min_by(|a, b| (a.offset - end).abs().total_cmp(&(b.offset - end).abs()))?;
            match self.strictness {
                Some(SnapStrictness::Proximity)
                    if (best.offset - end).abs() > self.proximity_limit(axis) && !best.stop_always =>
                {
                    None
                }
                _ => Some(best),
            }
        };
        let x = pick(Axis::X, from.0, intended_end.0);
        let y = pick(Axis::Y, from.1, intended_end.1);
        self.finish(intended_end, x, y)
    }

    /// After layout, resize or a snap style change: move to the nearest snap
    /// position when the container was resting on one (`was_snapped`) or is
    /// mandatory. A proximity container the user scrolled away stays put.
    pub(crate) fn resnap(&self, current: (f32, f32), was_snapped: bool) -> SnapResult {
        if !was_snapped && self.strictness != Some(SnapStrictness::Mandatory) {
            return SnapResult {
                offset: current,
                area_x: None,
                area_y: None,
                snapped: false,
            };
        }
        // No start: re-snapping is not a user scroll, so no `always` clipping.
        let x = self.pick_nearest(Axis::X, None, current.0);
        let y = self.pick_nearest(Axis::Y, None, current.1);
        self.finish(current, x, y)
    }

    fn next_in_direction(&self, axis: Axis, from: f32, direction: i8) -> Option<SnapPosition> {
        let positions = self.positions(axis);
        match direction.signum() {
            1 => positions.iter().copied().find(|p| p.offset > from + EPSILON),
            -1 => positions.iter().rev().copied().find(|p| p.offset < from - EPSILON),
            _ => None,
        }
    }

    fn finish(&self, requested: (f32, f32), x: Option<SnapPosition>, y: Option<SnapPosition>) -> SnapResult {
        let offset = (
            x.map_or_else(|| self.clamp(Axis::X, requested.0), |p| p.offset),
            y.map_or_else(|| self.clamp(Axis::Y, requested.1), |p| p.offset),
        );
        SnapResult {
            offset,
            area_x: x.map(|p| p.area),
            area_y: y.map(|p| p.area),
            snapped: (offset.0 - requested.0).abs() > EPSILON
                || (offset.1 - requested.1).abs() > EPSILON,
        }
    }

    /// Area ids resting at `offset` (within half a pixel). Used by the
    /// `scrollsnapchange` tracker to name the snap target without scrolling.
    pub(crate) fn areas_at(&self, offset: (f32, f32)) -> (Option<u64>, Option<u64>) {
        let find = |positions: &[SnapPosition], value: f32| {
            positions
                .iter()
                .find(|p| (p.offset - value).abs() <= EPSILON)
                .map(|p| p.area)
        };
        (find(&self.x, offset.0), find(&self.y, offset.1))
    }
}

/// First `scroll-snap-stop: always` position strictly between `start` and
/// `end` (inclusive of `end`) in the direction of travel.
fn first_always_stop(positions: &[SnapPosition], start: f32, end: f32) -> Option<SnapPosition> {
    if (end - start).abs() <= EPSILON {
        return None;
    }
    if end > start {
        positions
            .iter()
            .copied()
            .find(|p| p.stop_always && p.offset > start + EPSILON && p.offset <= end)
    } else {
        positions
            .iter()
            .rev()
            .copied()
            .find(|p| p.stop_always && p.offset < start - EPSILON && p.offset >= end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(strictness: SnapStrictness) -> SnapContainer {
        SnapContainer {
            axes: SnapAxes { x: false, y: true },
            strictness,
            scrollport_width: 100.0,
            scrollport_height: 100.0,
            padding: SnapInsets::default(),
            min_offset: (0.0, 0.0),
            max_offset: (0.0, 400.0),
        }
    }

    fn pages(stop_second: bool) -> Vec<SnapArea> {
        (0..5)
            .map(|i| SnapArea {
                id: i as u64,
                x: 0.0,
                y: i as f32 * 100.0,
                width: 100.0,
                height: 100.0,
                align_x: SnapAlign::None,
                align_y: SnapAlign::Start,
                stop_always: stop_second && i == 1,
            })
            .collect()
    }

    #[test]
    fn mandatory_snaps_to_nearest_start() {
        let solver = SnapSolver::new(&container(SnapStrictness::Mandatory), &pages(false));
        let result = solver.snap_for_end_position((0.0, 0.0), (0.0, 130.0));
        assert_eq!(result.offset, (0.0, 100.0));
        assert_eq!(result.area_y, Some(1));
        assert!(result.snapped);
    }

    #[test]
    fn proximity_ignores_far_positions() {
        let mut c = container(SnapStrictness::Proximity);
        c.max_offset = (0.0, 1000.0);
        let areas = vec![SnapArea {
            id: 9,
            x: 0.0,
            y: 500.0,
            width: 100.0,
            height: 100.0,
            align_x: SnapAlign::None,
            align_y: SnapAlign::Start,
            stop_always: false,
        }];
        let solver = SnapSolver::new(&c, &areas);
        assert!(!solver.snap_for_end_position((0.0, 0.0), (0.0, 100.0)).snapped);
        assert!(solver.snap_for_end_position((0.0, 400.0), (0.0, 480.0)).snapped);
    }

    #[test]
    fn stop_always_blocks_passing() {
        let solver = SnapSolver::new(&container(SnapStrictness::Mandatory), &pages(true));
        let result = solver.snap_for_end_position((0.0, 0.0), (0.0, 380.0));
        assert_eq!(result.offset.1, 100.0);
    }

    #[test]
    fn keyboard_steps_to_next_position() {
        let solver = SnapSolver::new(&container(SnapStrictness::Mandatory), &pages(false));
        let result = solver.snap_for_end_and_direction((0.0, 100.0), (0.0, 140.0));
        assert_eq!(result.offset.1, 200.0);
        let back = solver.snap_for_end_and_direction((0.0, 100.0), (0.0, 60.0));
        assert_eq!(back.offset.1, 0.0);
    }

    #[test]
    fn center_and_padding() {
        let mut c = container(SnapStrictness::Mandatory);
        c.padding.top = 20.0;
        c.padding.bottom = 20.0;
        let mut areas = pages(false);
        areas[2].align_y = SnapAlign::Center;
        let solver = SnapSolver::new(&c, &areas);
        // Snapport is 60 high; the 100 high area centred: 250 - 20 - 30 = 200.
        assert_eq!(solver.areas_at((0.0, 200.0)).1, Some(2));
    }

    #[test]
    fn none_type_is_inert() {
        let solver = SnapSolver::new(&container(SnapStrictness::None), &pages(false));
        assert!(solver.is_empty());
    }

    #[test]
    fn block_axis_follows_writing_mode() {
        assert_eq!(
            SnapAxes::resolve(SnapAxisKeyword::Block, true),
            SnapAxes { x: false, y: true }
        );
        assert_eq!(
            SnapAxes::resolve(SnapAxisKeyword::Block, false),
            SnapAxes { x: true, y: false }
        );
    }
}
