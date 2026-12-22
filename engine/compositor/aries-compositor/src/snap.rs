//! Scroll snapping on the compositor thread. The positions come from the
//! page's own snap solver (`aries_layout` `SnapSolver`, exported per scroll
//! container with each commit); the picking rules below are the same as that
//! solver's: nearest position to the intended end, `scroll-snap-stop: always`
//! positions cannot be passed, proximity snapping only within a third of the
//! snapport.

use aries_ipc::{DecodeError, Decoder, Encoder, Wire};

use crate::geometry::{Point, read_f32, wire_f32};

const PROXIMITY_FRACTION: f32 = 0.3333;
const EPSILON: f32 = 0.5;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SnapPoints {
    pub mandatory: bool,
    /// `(scroll offset, scroll-snap-stop: always)`, sorted.
    pub x: Vec<(f32, bool)>,
    pub y: Vec<(f32, bool)>,
    /// Snapport size.
    pub port: (f32, f32),
}

impl SnapPoints {
    pub fn is_empty(&self) -> bool {
        self.x.is_empty() && self.y.is_empty()
    }

    /// Where a scroll from `start` that would end at `end` lands.
    pub fn snap_end(&self, start: Point, end: Point) -> Point {
        Point::new(
            self.pick(&self.x, self.port.0, Some(start.x), end.x).unwrap_or(end.x),
            self.pick(&self.y, self.port.1, Some(start.y), end.y).unwrap_or(end.y),
        )
    }

    /// Keyboard and page scrolls: the nearest position in the scroll's
    /// direction to the intended end.
    pub fn snap_end_and_direction(&self, from: Point, end: Point) -> Point {
        Point::new(
            self.pick_directed(&self.x, self.port.0, from.x, end.x).unwrap_or(end.x),
            self.pick_directed(&self.y, self.port.1, from.y, end.y).unwrap_or(end.y),
        )
    }

    fn pick(&self, positions: &[(f32, bool)], port: f32, start: Option<f32>, end: f32) -> Option<f32> {
        if positions.is_empty() {
            return None;
        }
        let mut end = end;
        if let Some(start) = start
            && let Some(stop) = first_always_stop(positions, start, end)
        {
            end = stop;
        }
        let (best, always) = positions
            .iter()
            .copied()
            .min_by(|a, b| (a.0 - end).abs().total_cmp(&(b.0 - end).abs()))?;
        if self.mandatory {
            return Some(best);
        }
        let clipped = start.is_some_and(|s| (end - s).abs() > EPSILON && always);
        ((best - end).abs() <= port * PROXIMITY_FRACTION || clipped).then_some(best)
    }

    fn pick_directed(&self, positions: &[(f32, bool)], port: f32, from: f32, end: f32) -> Option<f32> {
        let direction = (end - from).partial_cmp(&0.0).map_or(0, |ordering| ordering as i8);
        if direction == 0 {
            return self.pick(positions, port, Some(from), end);
        }
        let ahead: Vec<(f32, bool)> = positions
            .iter()
            .copied()
            .filter(|p| if direction > 0 { p.0 > from + EPSILON } else { p.0 < from - EPSILON })
            .collect();
        if ahead.is_empty() {
            return if self.mandatory {
                positions
                    .iter()
                    .copied()
                    .min_by(|a, b| (a.0 - from).abs().total_cmp(&(b.0 - from).abs()))
                    .map(|p| p.0)
            } else {
                None
            };
        }
        let mut end = end;
        if let Some(stop) = first_always_stop(&ahead, from, end) {
            end = stop;
        }
        let (best, always) = ahead
            .iter()
            .copied()
            .min_by(|a, b| (a.0 - end).abs().total_cmp(&(b.0 - end).abs()))?;
        if !self.mandatory && (best - end).abs() > port * PROXIMITY_FRACTION && !always {
            return None;
        }
        Some(best)
    }
}

fn first_always_stop(positions: &[(f32, bool)], start: f32, end: f32) -> Option<f32> {
    if (end - start).abs() <= EPSILON {
        return None;
    }
    if end > start {
        positions.iter().find(|p| p.1 && p.0 > start + EPSILON && p.0 <= end).map(|p| p.0)
    } else {
        positions.iter().rev().find(|p| p.1 && p.0 < start - EPSILON && p.0 >= end).map(|p| p.0)
    }
}

impl Wire for SnapPoints {
    fn encode(&self, out: &mut Encoder) {
        out.bool(self.mandatory);
        for list in [&self.x, &self.y] {
            out.u32(list.len() as u32);
            for (offset, always) in list.iter() {
                wire_f32(out, *offset);
                out.bool(*always);
            }
        }
        wire_f32(out, self.port.0);
        wire_f32(out, self.port.1);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        let mandatory = input.bool()?;
        let mut lists = [Vec::new(), Vec::new()];
        for list in &mut lists {
            let count = input.u32()? as usize;
            if count > 4096 || count > input.remaining() {
                return Err(DecodeError::TooLong);
            }
            for _ in 0..count {
                list.push((read_f32(input)?, input.bool()?));
            }
        }
        let [x, y] = lists;
        Ok(Self { mandatory, x, y, port: (read_f32(input)?, read_f32(input)?) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages(mandatory: bool, stop: bool) -> SnapPoints {
        SnapPoints {
            mandatory,
            x: Vec::new(),
            y: (0..5).map(|i| (i as f32 * 100.0, stop && i == 1)).collect(),
            port: (100.0, 100.0),
        }
    }

    #[test]
    fn mandatory_snaps_to_nearest_and_proximity_ignores_far() {
        let snap = pages(true, false);
        assert_eq!(snap.snap_end(Point::ZERO, Point::new(0.0, 140.0)).y, 100.0);
        let loose = SnapPoints { mandatory: false, ..pages(false, false) };
        assert_eq!(loose.snap_end(Point::ZERO, Point::new(0.0, 150.0)).y, 150.0);
        assert_eq!(loose.snap_end(Point::ZERO, Point::new(0.0, 120.0)).y, 100.0);
    }

    #[test]
    fn always_stop_is_not_passed_and_keys_move_one_page() {
        let snap = pages(true, true);
        assert_eq!(snap.snap_end(Point::ZERO, Point::new(0.0, 380.0)).y, 100.0);
        let snap = pages(true, false);
        assert_eq!(snap.snap_end_and_direction(Point::new(0.0, 100.0), Point::new(0.0, 140.0)).y, 200.0);
    }
}
