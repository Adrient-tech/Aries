//! The animation function: `values` / `from` / `to` / `by`, `keyTimes`,
//! `calcMode` (discrete, linear, paced, spline with `keySplines`),
//! `additive` and `accumulate`.

use super::spec::{AnimationKind, AnimationSpec, CalcMode};
use super::value::{Value, parse_numbers};

/// The values an animation interpolates through, resolved against the
/// underlying value (needed by `to` and `by` animations).
#[derive(Clone, Debug)]
pub struct ResolvedValues {
    pub values: Vec<Value>,
    /// `to` animation: the first value is the underlying value, and
    /// `additive`/`accumulate` do not apply.
    pub to_only: bool,
    /// `by` without `from`: always additive.
    pub implicit_sum: bool,
}

/// Result of sampling the function at one point of the simple duration.
#[derive(Clone, Debug)]
pub struct FunctionOutput {
    pub value: Value,
    pub additive: bool,
}

impl AnimationSpec {
    fn parse_value(&self, text: &str) -> Value {
        if self.kind == AnimationKind::AnimateTransform {
            // Transform arguments are always numbers; a one-number value is
            // still a list so all entries have the same shape.
            return match parse_numbers(text) {
                Some(numbers) => Value::List(normalize_transform_args(
                    &self.transform_type,
                    numbers,
                )
                .unwrap_or_default()),
                None => Value::Text(text.to_owned()),
            };
        }
        let is_path = self.attribute_name.as_deref() == Some("d");
        Value::parse(text, is_path)
    }

    /// Turns `values` / `from` / `to` / `by` into a value list. `None` means
    /// the animation is in error and has no effect.
    pub fn resolve_values(&self, underlying: Option<&Value>) -> Option<ResolvedValues> {
        if self.error {
            return None;
        }
        let parse = |text: &str| self.parse_value(text);
        let (values, to_only, implicit_sum) = if !self.values.is_empty() {
            (self.values.iter().map(|v| parse(v.as_str())).collect::<Vec<_>>(), false, false)
        } else if self.kind == AnimationKind::Set {
            (vec![parse(self.to.as_deref()?)], false, false)
        } else {
            match (&self.from, &self.to, &self.by) {
                (Some(from), Some(to), _) => (vec![parse(from), parse(to)], false, false),
                (Some(from), None, Some(by)) => {
                    let from = parse(from);
                    let end = from.add(&parse(by));
                    (vec![from, end], false, false)
                }
                (None, Some(to), _) => {
                    let to = parse(to);
                    let from = match underlying {
                        Some(base) if base.compatible(&to) => base.clone(),
                        _ => to.zero_like(),
                    };
                    (vec![from, to], true, false)
                }
                (None, None, Some(by)) => {
                    let by = parse(by);
                    (vec![by.zero_like(), by], false, true)
                }
                _ => return None,
            }
        };
        if values.iter().any(|v| matches!(v, Value::List(l) if l.is_empty())) {
            return None;
        }
        Some(ResolvedValues {
            values,
            to_only,
            implicit_sum,
        })
    }

    /// Effective key times for `count` values, or `None` when the
    /// `keyTimes` / `keySplines` attributes are inconsistent (an error).
    fn effective_key_times(&self, values: &[Value]) -> Option<Vec<f64>> {
        let count = values.len();
        if self.calc_mode == CalcMode::Paced {
            return paced_key_times(values);
        }
        let times = if self.key_times.is_empty() {
            if self.calc_mode == CalcMode::Discrete {
                (0..count).map(|i| i as f64 / count as f64).collect()
            } else if count == 1 {
                vec![0.0]
            } else {
                (0..count).map(|i| i as f64 / (count - 1) as f64).collect()
            }
        } else {
            if self.key_times.len() != count {
                return None;
            }
            if self.key_times[0] != 0.0 {
                return None;
            }
            if self.calc_mode != CalcMode::Discrete
                && count > 1
                && (self.key_times[count - 1] - 1.0).abs() > f64::EPSILON
            {
                return None;
            }
            if self.key_times.windows(2).any(|pair| pair[1] < pair[0]) {
                return None;
            }
            self.key_times.clone()
        };
        if self.calc_mode == CalcMode::Spline && self.key_splines.len() + 1 != count {
            return None;
        }
        Some(times)
    }

    /// Samples the function at `progress` (0..=1 of the simple duration).
    /// `iteration` is the zero-based repeat index, used by `accumulate`.
    pub fn sample(
        &self,
        resolved: &ResolvedValues,
        progress: f64,
        iteration: u64,
    ) -> Option<FunctionOutput> {
        let values = &resolved.values;
        let times = self.effective_key_times(values)?;
        let progress = progress.clamp(0.0, 1.0);
        let count = values.len();
        let mut value = if count == 1 {
            values[0].clone()
        } else if self.calc_mode == CalcMode::Discrete {
            let index = times
                .iter()
                .rposition(|time| *time <= progress)
                .unwrap_or(0);
            values[index].clone()
        } else {
            // Last segment i (never the final key) with times[i] <= progress.
            let segment = (0..count - 1)
                .rev()
                .find(|&i| times[i] <= progress)
                .unwrap_or(0);
            let span = times[segment + 1] - times[segment];
            let mut local = if span <= 0.0 {
                1.0
            } else {
                ((progress - times[segment]) / span).clamp(0.0, 1.0)
            };
            if self.calc_mode == CalcMode::Spline {
                let [x1, y1, x2, y2] = self.key_splines[segment];
                local = cubic_bezier(x1, y1, x2, y2, local);
            }
            values[segment].lerp(&values[segment + 1], local)
        };
        if self.accumulate_sum && !resolved.to_only && iteration > 0 {
            if let Some(last) = values.last() {
                value = value.add(&last.scale(iteration as f64));
            }
        }
        let additive = !resolved.to_only
            && self.kind != AnimationKind::Set
            && (self.additive_sum || resolved.implicit_sum);
        Some(FunctionOutput { value, additive })
    }
}

fn paced_key_times(values: &[Value]) -> Option<Vec<f64>> {
    let count = values.len();
    if count == 1 {
        return Some(vec![0.0]);
    }
    let mut distances = Vec::with_capacity(count - 1);
    for pair in values.windows(2) {
        match pair[0].distance(&pair[1]) {
            Some(distance) => distances.push(distance),
            // No distance for this shape: paced degrades to evenly spaced.
            None => {
                return Some((0..count).map(|i| i as f64 / (count - 1) as f64).collect());
            }
        }
    }
    let total: f64 = distances.iter().sum();
    if total <= 0.0 {
        return Some((0..count).map(|i| i as f64 / (count - 1) as f64).collect());
    }
    let mut times = Vec::with_capacity(count);
    let mut sum = 0.0;
    times.push(0.0);
    for distance in distances {
        sum += distance;
        times.push((sum / total).min(1.0));
    }
    if let Some(last) = times.last_mut() {
        *last = 1.0;
    }
    Some(times)
}

/// Pads/validates `<animateTransform>` arguments to the fixed arity used for
/// interpolation: translate 2, scale 2, rotate 3, skewX/skewY 1.
pub fn normalize_transform_args(kind: &str, numbers: Vec<f64>) -> Option<Vec<f64>> {
    match (kind, numbers.as_slice()) {
        ("translate", [x]) => Some(vec![*x, 0.0]),
        ("translate", [x, y]) => Some(vec![*x, *y]),
        ("scale", [s]) => Some(vec![*s, *s]),
        ("scale", [x, y]) => Some(vec![*x, *y]),
        ("rotate", [a]) => Some(vec![*a, 0.0, 0.0]),
        ("rotate", [a, cx, cy]) => Some(vec![*a, *cx, *cy]),
        ("skewX" | "skewY", [a]) => Some(vec![*a]),
        _ => None,
    }
}

/// Serializes interpolated transform arguments as a transform function.
pub fn transform_function_text(kind: &str, args: &[f64]) -> Option<String> {
    use super::value::fmt_number as n;
    Some(match (kind, args) {
        ("translate", [x, y]) => format!("translate({} {})", n(*x), n(*y)),
        ("scale", [x, y]) => format!("scale({} {})", n(*x), n(*y)),
        ("rotate", [a, cx, cy]) => {
            if *cx == 0.0 && *cy == 0.0 {
                format!("rotate({})", n(*a))
            } else {
                format!("rotate({} {} {})", n(*a), n(*cx), n(*cy))
            }
        }
        ("skewX", [a]) => format!("skewX({})", n(*a)),
        ("skewY", [a]) => format!("skewY({})", n(*a)),
        _ => return None,
    })
}

/// CSS-style cubic Bezier easing: control points (x1,y1) (x2,y2) with the
/// end points fixed at (0,0) and (1,1). Solves x(t) = `x`, returns y(t).
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let coordinate = |a: f64, b: f64, t: f64| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let derivative = |a: f64, b: f64, t: f64| {
        let u = 1.0 - t;
        3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
    };
    // Newton-Raphson first, bisection when the slope is too flat.
    let mut t = x;
    for _ in 0..8 {
        let error = coordinate(x1, x2, t) - x;
        if error.abs() < 1e-7 {
            return coordinate(y1, y2, t);
        }
        let slope = derivative(x1, x2, t);
        if slope.abs() < 1e-6 {
            break;
        }
        t -= error / slope;
    }
    let (mut low, mut high) = (0.0_f64, 1.0_f64);
    t = x;
    for _ in 0..48 {
        let value = coordinate(x1, x2, t);
        if (value - x).abs() < 1e-7 {
            break;
        }
        if value < x {
            low = t;
        } else {
            high = t;
        }
        t = (low + high) / 2.0;
    }
    coordinate(y1, y2, t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smil::spec::AnimationSpec;
    use std::collections::HashMap;

    fn spec(kind: AnimationKind, attrs: &[(&str, &str)]) -> AnimationSpec {
        let map: HashMap<String, String> = attrs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        AnimationSpec::from_attributes(kind, &|name| map.get(name).cloned(), None)
    }

    #[test]
    fn linear_from_to() {
        let spec = spec(AnimationKind::Animate, &[("attributeName", "r"), ("from", "0"), ("to", "10")]);
        let resolved = spec.resolve_values(None).unwrap();
        let out = spec.sample(&resolved, 0.5, 0).unwrap();
        assert_eq!(out.value.serialize(), "5");
    }

    #[test]
    fn discrete_values() {
        let spec = spec(
            AnimationKind::Animate,
            &[("attributeName", "fill"), ("values", "red;blue"), ("calcMode", "discrete")],
        );
        let resolved = spec.resolve_values(None).unwrap();
        assert_eq!(spec.sample(&resolved, 0.25, 0).unwrap().value.serialize(), "rgb(255, 0, 0)");
        assert_eq!(spec.sample(&resolved, 0.75, 0).unwrap().value.serialize(), "rgb(0, 0, 255)");
    }

    #[test]
    fn paced_uses_distance() {
        let spec = spec(
            AnimationKind::Animate,
            &[("attributeName", "x"), ("values", "0;10;110"), ("calcMode", "paced")],
        );
        let resolved = spec.resolve_values(None).unwrap();
        // Total distance 110: progress 0.5 is at 55.
        assert_eq!(spec.sample(&resolved, 0.5, 0).unwrap().value.serialize(), "55");
    }

    #[test]
    fn spline_ease_in_out_is_symmetric() {
        let mid = cubic_bezier(0.42, 0.0, 0.58, 1.0, 0.5);
        assert!((mid - 0.5).abs() < 1e-4);
    }
}
