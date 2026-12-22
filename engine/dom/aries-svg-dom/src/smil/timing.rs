//! SMIL timing arithmetic: simple duration, active duration, and where in the
//! simple duration a given document time falls.

use super::spec::{Fill, TimingSpec};

impl TimingSpec {
    /// Simple duration in seconds; infinite when `dur` is indefinite.
    pub fn simple_duration(&self) -> f64 {
        self.dur.unwrap_or(f64::INFINITY)
    }

    /// Active duration of an interval that starts at `begin` and would be
    /// ended by `end_instance` (infinite when no `end` instance applies).
    pub fn active_duration(&self, begin: f64, end_instance: f64) -> f64 {
        let simple = self.simple_duration();
        let repeat_limit = match (self.repeat_count, self.repeat_dur) {
            (None, None) => simple,
            (count, duration) => {
                let by_count = match count {
                    Some(_) if simple == 0.0 => 0.0,
                    Some(count) => simple * count,
                    None => f64::INFINITY,
                };
                let by_duration = duration.unwrap_or(f64::INFINITY);
                by_count.min(by_duration)
            }
        };
        let repeat_limit = if repeat_limit.is_nan() { 0.0 } else { repeat_limit };
        let until_end = end_instance - begin;
        let mut active = repeat_limit.min(until_end);
        if active > self.max {
            active = self.max;
        }
        if active < self.min {
            active = self.min;
        }
        active.max(0.0)
    }

    /// Where `time` falls in the interval `[begin, end)`.
    pub fn sample(&self, begin: f64, end: f64, time: f64) -> Option<TimeSample> {
        if time < begin {
            return None;
        }
        let ended = time >= end;
        if ended && self.fill != Fill::Freeze {
            return None;
        }
        let local = if ended { end - begin } else { time - begin };
        let simple = self.simple_duration();
        if !simple.is_finite() {
            // An indefinite simple duration never leaves its first value.
            return Some(TimeSample {
                progress: 0.0,
                iteration: 0,
                frozen: ended,
            });
        }
        if simple == 0.0 {
            return Some(TimeSample {
                progress: 1.0,
                iteration: 0,
                frozen: ended,
            });
        }
        let mut iteration = (local / simple).floor();
        let mut within = local - iteration * simple;
        // A freeze exactly on an iteration boundary holds the END of the last
        // iteration, not the start of the next.
        if ended && local > 0.0 && within <= simple * 1e-9 {
            iteration -= 1.0;
            within = simple;
        }
        // Floating point can land a hair under a boundary.
        if !ended && simple - within <= simple * 1e-12 {
            iteration += 1.0;
            within = 0.0;
        }
        Some(TimeSample {
            progress: (within / simple).clamp(0.0, 1.0),
            iteration: iteration.max(0.0) as u64,
            frozen: ended,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeSample {
    /// 0..=1 position in the simple duration.
    pub progress: f64,
    /// Zero-based repeat index.
    pub iteration: u64,
    pub frozen: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(dur: f64) -> TimingSpec {
        TimingSpec {
            dur: Some(dur),
            ..TimingSpec::default()
        }
    }

    #[test]
    fn repeat_count_sets_active_duration() {
        let spec = TimingSpec {
            repeat_count: Some(2.5),
            ..timing(2.0)
        };
        assert_eq!(spec.active_duration(0.0, f64::INFINITY), 5.0);
    }

    #[test]
    fn freeze_on_boundary_holds_end_of_last_iteration() {
        let spec = TimingSpec {
            repeat_count: Some(2.0),
            fill: Fill::Freeze,
            ..timing(1.0)
        };
        let sample = spec.sample(0.0, 2.0, 10.0).unwrap();
        assert_eq!(sample.progress, 1.0);
        assert_eq!(sample.iteration, 1);
        assert!(sample.frozen);
    }

    #[test]
    fn midway_sample() {
        let spec = timing(2.0);
        let sample = spec.sample(1.0, 3.0, 2.5).unwrap();
        assert!((sample.progress - 0.75).abs() < 1e-12);
    }
}
