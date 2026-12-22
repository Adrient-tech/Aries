//! `<animateMotion>`: a position (and optional direction) along a path or a
//! list of points, turned into a `translate(..) rotate(..)` transform that
//! the engine appends to the target's own transform.

use aries_svg::{
    SvgGeometryElement, SvgGeometryPoint, SvgGeometrySegment, point_at_length, segments_for_element,
};

use super::function::{ResolvedValues, cubic_bezier};
use super::spec::{AnimationSpec, CalcMode, MotionRotate};
use super::value::{Value, fmt_number};

/// The geometry an `<animateMotion>` follows, built once per spec change.
#[derive(Clone)]
pub enum MotionModel {
    Path(MotionPath),
    /// `values` / `from` / `to` / `by` point lists, driven by the generic
    /// animation function.
    Points(ResolvedValues),
}

#[derive(Clone)]
pub struct MotionPath {
    segments: Vec<SvgGeometrySegment>,
    /// Length of each segment and the running total before it.
    lengths: Vec<f64>,
    starts: Vec<f64>,
    total: f64,
}

impl MotionPath {
    pub fn parse(path_data: &str) -> Option<MotionPath> {
        let segments = segments_for_element(SvgGeometryElement::from_path_data(path_data));
        if segments.is_empty() {
            return None;
        }
        let lengths: Vec<f64> = segments.iter().map(SvgGeometrySegment::length).collect();
        let mut starts = Vec::with_capacity(lengths.len());
        let mut total = 0.0;
        for length in &lengths {
            starts.push(total);
            total += length;
        }
        Some(MotionPath {
            segments,
            lengths,
            starts,
            total,
        })
    }

    fn at_distance(&self, distance: f64) -> (f64, f64) {
        let SvgGeometryPoint { x, y } = point_at_length(&self.segments, distance.clamp(0.0, self.total));
        (x, y)
    }

    fn end_point(&self) -> (f64, f64) {
        self.at_distance(self.total)
    }

    /// Position for `fraction` of the path length.
    fn at_fraction(&self, fraction: f64) -> (f64, f64) {
        self.at_distance(fraction.clamp(0.0, 1.0) * self.total)
    }

    /// Position when time is shared evenly between path segments (the
    /// `linear` / `discrete` modes without `keyPoints`).
    fn at_segment_progress(&self, progress: f64) -> (f64, f64) {
        let count = self.segments.len();
        let scaled = progress.clamp(0.0, 1.0) * count as f64;
        let index = (scaled.floor() as usize).min(count - 1);
        let local = scaled - index as f64;
        self.at_distance(self.starts[index] + local.clamp(0.0, 1.0) * self.lengths[index])
    }
}

impl MotionModel {
    pub fn build(spec: &AnimationSpec) -> Option<MotionModel> {
        if spec.error {
            return None;
        }
        if let Some(path) = &spec.motion_path {
            return MotionPath::parse(path).map(MotionModel::Path);
        }
        let resolved = spec.resolve_values(None)?;
        let all_points = resolved
            .values
            .iter()
            .all(|value| matches!(value, Value::List(items) if items.len() == 2));
        all_points.then_some(MotionModel::Points(resolved))
    }
}

/// Position and direction at one sample.
pub struct MotionSample {
    pub x: f64,
    pub y: f64,
    /// Degrees; `None` for a fixed `rotate` of 0 so no `rotate()` is written.
    pub angle: f64,
}

impl MotionSample {
    pub fn transform_text(&self) -> String {
        if self.angle == 0.0 {
            format!("translate({} {})", fmt_number(self.x), fmt_number(self.y))
        } else {
            format!(
                "translate({} {}) rotate({})",
                fmt_number(self.x),
                fmt_number(self.y),
                fmt_number(self.angle)
            )
        }
    }
}

pub fn sample_motion(
    spec: &AnimationSpec,
    model: &MotionModel,
    progress: f64,
    iteration: u64,
) -> Option<MotionSample> {
    let position = |p: f64| position_at(spec, model, p);
    let (mut x, mut y) = position(progress)?;
    if spec.accumulate_sum && iteration > 0 {
        let (end_x, end_y) = match model {
            MotionModel::Path(path) => path.end_point(),
            MotionModel::Points(resolved) => match resolved.values.last() {
                Some(Value::List(items)) if items.len() == 2 => (items[0], items[1]),
                _ => (0.0, 0.0),
            },
        };
        x += end_x * iteration as f64;
        y += end_y * iteration as f64;
    }
    let angle = match spec.rotate {
        MotionRotate::Angle(angle) => angle,
        MotionRotate::Auto | MotionRotate::AutoReverse => {
            // Direction from a short finite difference around the point.
            let epsilon = 1e-4;
            let before = (progress - epsilon).max(0.0);
            let after = (progress + epsilon).min(1.0);
            let (x0, y0) = position(before)?;
            let (x1, y1) = position(after)?;
            let (dx, dy) = (x1 - x0, y1 - y0);
            let mut degrees = if dx == 0.0 && dy == 0.0 {
                0.0
            } else {
                dy.atan2(dx).to_degrees()
            };
            if spec.rotate == MotionRotate::AutoReverse {
                degrees += 180.0;
            }
            degrees
        }
    };
    Some(MotionSample { x, y, angle })
}

fn position_at(spec: &AnimationSpec, model: &MotionModel, progress: f64) -> Option<(f64, f64)> {
    match model {
        MotionModel::Points(resolved) => {
            let output = spec.sample(resolved, progress, 0)?;
            match output.value {
                Value::List(items) if items.len() == 2 => Some((items[0], items[1])),
                _ => None,
            }
        }
        MotionModel::Path(path) => {
            if spec.calc_mode == CalcMode::Paced {
                return Some(path.at_fraction(progress));
            }
            if !spec.key_points.is_empty() {
                return key_point_position(spec, path, progress);
            }
            Some(path.at_segment_progress(progress))
        }
    }
}

/// `keyPoints` give the fraction of the path length reached at each key time.
fn key_point_position(spec: &AnimationSpec, path: &MotionPath, progress: f64) -> Option<(f64, f64)> {
    let points = &spec.key_points;
    let times = &spec.key_times;
    // keyTimes and keyPoints must pair up and run over the whole duration.
    if times.len() != points.len()
        || times.first() != Some(&0.0)
        || (spec.calc_mode != CalcMode::Discrete && times.last() != Some(&1.0))
        || times.windows(2).any(|pair| pair[1] < pair[0])
    {
        return None;
    }
    let progress = progress.clamp(0.0, 1.0);
    if points.len() == 1 {
        return Some(path.at_fraction(points[0]));
    }
    if spec.calc_mode == CalcMode::Discrete {
        let index = times.iter().rposition(|time| *time <= progress).unwrap_or(0);
        return Some(path.at_fraction(points[index]));
    }
    let segment = (0..points.len() - 1)
        .rev()
        .find(|&i| times[i] <= progress)
        .unwrap_or(0);
    let span = times[segment + 1] - times[segment];
    let mut local = if span <= 0.0 {
        1.0
    } else {
        ((progress - times[segment]) / span).clamp(0.0, 1.0)
    };
    if spec.calc_mode == CalcMode::Spline {
        let [x1, y1, x2, y2] = *spec.key_splines.get(segment)?;
        local = cubic_bezier(x1, y1, x2, y2, local);
    }
    let fraction = points[segment] + (points[segment + 1] - points[segment]) * local;
    Some(path.at_fraction(fraction))
}
