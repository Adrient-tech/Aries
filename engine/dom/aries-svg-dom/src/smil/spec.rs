//! The parsed form of one `<animate>`, `<set>`, `<animateTransform>` or
//! `<animateMotion>` element: timing attributes plus the animation function.

use super::clock::{TimeSpec, parse_clock_value, parse_time_list};
use super::value::{parse_numbers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationKind {
    Animate,
    Set,
    AnimateTransform,
    AnimateMotion,
}

impl AnimationKind {
    pub fn from_local_name(name: &str) -> Option<Self> {
        match name {
            "animate" => Some(Self::Animate),
            "set" => Some(Self::Set),
            "animateTransform" => Some(Self::AnimateTransform),
            "animateMotion" => Some(Self::AnimateMotion),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalcMode {
    Discrete,
    Linear,
    Paced,
    Spline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restart {
    Always,
    WhenNotActive,
    Never,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Remove,
    Freeze,
}

#[derive(Clone, Debug)]
pub struct TimingSpec {
    pub begin: Vec<TimeSpec>,
    /// Empty when `end` is not specified (or invalid).
    pub end: Vec<TimeSpec>,
    /// `None` is "indefinite" (also used for `media`).
    pub dur: Option<f64>,
    pub min: f64,
    pub max: f64,
    /// `f64::INFINITY` for `repeatCount="indefinite"`.
    pub repeat_count: Option<f64>,
    pub repeat_dur: Option<f64>,
    pub fill: Fill,
    pub restart: Restart,
}

impl Default for TimingSpec {
    fn default() -> Self {
        Self {
            begin: vec![TimeSpec::Offset(0.0)],
            end: Vec::new(),
            dur: None,
            min: 0.0,
            max: f64::INFINITY,
            repeat_count: None,
            repeat_dur: None,
            fill: Fill::Remove,
            restart: Restart::Always,
        }
    }
}

/// How an `<animateMotion>` rotates its element.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MotionRotate {
    Angle(f64),
    Auto,
    AutoReverse,
}

#[derive(Clone, Debug)]
pub struct AnimationSpec {
    pub kind: AnimationKind,
    /// `attributeName` as written (`xlink:href` keeps its prefix).
    pub attribute_name: Option<String>,
    pub timing: TimingSpec,
    pub calc_mode: CalcMode,
    pub values: Vec<String>,
    pub key_times: Vec<f64>,
    pub key_splines: Vec<[f64; 4]>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub by: Option<String>,
    pub additive_sum: bool,
    pub accumulate_sum: bool,
    /// `type` of `<animateTransform>`: translate, scale, rotate, skewX, skewY.
    pub transform_type: String,
    /// `<animateMotion>` path data (`path` attribute, or the referenced
    /// element's geometry from an `<mpath>` child, resolved by the caller).
    pub motion_path: Option<String>,
    pub key_points: Vec<f64>,
    pub rotate: MotionRotate,
    /// A value attribute failed to parse: the animation has no effect.
    pub error: bool,
}

impl AnimationSpec {
    /// Reads the animation attributes through `get` (attribute local name ->
    /// value). `mpath_data` is the path data found through an `<mpath>` child.
    pub fn from_attributes(
        kind: AnimationKind,
        get: &dyn Fn(&str) -> Option<String>,
        mpath_data: Option<String>,
    ) -> Self {
        let mut timing = TimingSpec::default();
        let mut error = false;

        if let Some(raw) = get("begin") {
            if let Some(list) = parse_time_list(&raw) {
                timing.begin = list;
            }
        }
        if let Some(raw) = get("end") {
            if let Some(list) = parse_time_list(&raw) {
                timing.end = list;
            }
        }
        timing.dur = get("dur").and_then(|raw| parse_duration(&raw));
        if let Some(raw) = get("min") {
            let raw = raw.trim();
            if raw != "media" {
                if let Some(value) = parse_clock_value(raw).filter(|v| *v >= 0.0) {
                    timing.min = value;
                }
            }
        }
        if let Some(raw) = get("max") {
            let raw = raw.trim();
            if raw != "media" {
                if let Some(value) = parse_clock_value(raw).filter(|v| *v >= 0.0) {
                    timing.max = value;
                }
            }
        }
        if timing.max < timing.min {
            // SMIL: an invalid min/max pair is ignored.
            timing.min = 0.0;
            timing.max = f64::INFINITY;
        }
        timing.repeat_count = get("repeatCount").and_then(|raw| {
            let raw = raw.trim();
            if raw == "indefinite" {
                Some(f64::INFINITY)
            } else {
                raw.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)
            }
        });
        timing.repeat_dur = get("repeatDur").and_then(|raw| parse_duration(&raw));
        if get("repeatDur").is_some_and(|raw| raw.trim() == "indefinite") {
            timing.repeat_dur = Some(f64::INFINITY);
        }
        if get("fill").is_some_and(|raw| raw.trim() == "freeze") {
            timing.fill = Fill::Freeze;
        }
        timing.restart = match get("restart").as_deref().map(str::trim) {
            Some("whenNotActive") => Restart::WhenNotActive,
            Some("never") => Restart::Never,
            _ => Restart::Always,
        };

        let default_calc = match kind {
            AnimationKind::Set => CalcMode::Discrete,
            AnimationKind::AnimateMotion => CalcMode::Paced,
            _ => CalcMode::Linear,
        };
        let calc_mode = match get("calcMode").as_deref().map(str::trim) {
            Some("discrete") => CalcMode::Discrete,
            Some("linear") => CalcMode::Linear,
            Some("paced") => CalcMode::Paced,
            Some("spline") => CalcMode::Spline,
            _ => default_calc,
        };

        let values: Vec<String> = get("values")
            .map(|raw| {
                raw.split(';')
                    .map(|part| part.trim().to_owned())
                    .filter(|part| !part.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let mut key_times = Vec::new();
        if let Some(raw) = get("keyTimes") {
            for part in raw.split(';').map(str::trim).filter(|p| !p.is_empty()) {
                match part.parse::<f64>() {
                    Ok(value) if (0.0..=1.0).contains(&value) => key_times.push(value),
                    _ => error = true,
                }
            }
        }
        let mut key_splines = Vec::new();
        if let Some(raw) = get("keySplines") {
            for part in raw.split(';').map(str::trim).filter(|p| !p.is_empty()) {
                match parse_numbers(part).as_deref() {
                    Some([x1, y1, x2, y2])
                        if (0.0..=1.0).contains(x1) && (0.0..=1.0).contains(x2) =>
                    {
                        key_splines.push([*x1, *y1, *x2, *y2]);
                    }
                    _ => error = true,
                }
            }
        }

        let key_points = get("keyPoints")
            .map(|raw| {
                raw.split(';')
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(|p| p.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)))
                    .collect::<Option<Vec<f64>>>()
            })
            .unwrap_or_else(|| Some(Vec::new()));
        let key_points = match key_points {
            Some(points) => points,
            None => {
                error = true;
                Vec::new()
            }
        };

        let rotate = match get("rotate").as_deref().map(str::trim) {
            Some("auto") => MotionRotate::Auto,
            Some("auto-reverse") => MotionRotate::AutoReverse,
            Some(raw) => raw
                .parse::<f64>()
                .map(MotionRotate::Angle)
                .unwrap_or(MotionRotate::Angle(0.0)),
            None => MotionRotate::Angle(0.0),
        };

        let additive_sum = get("additive").is_some_and(|raw| raw.trim() == "sum");
        let accumulate_sum = get("accumulate").is_some_and(|raw| raw.trim() == "sum");
        let path_attribute = get("path").filter(|raw| !raw.trim().is_empty());

        let attribute_name = get("attributeName")
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        let transform_type = get("type")
            .map(|raw| raw.trim().to_owned())
            .unwrap_or_else(|| "translate".to_owned());

        Self {
            kind,
            attribute_name,
            timing,
            calc_mode,
            values,
            key_times,
            key_splines,
            from: get("from"),
            to: get("to"),
            by: get("by"),
            additive_sum,
            accumulate_sum,
            transform_type,
            motion_path: path_attribute.or(mpath_data),
            key_points,
            rotate,
            error,
        }
    }
}

/// `dur` / `repeatDur`: a clock value, or `indefinite`/`media` -> `None`.
fn parse_duration(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    if raw == "indefinite" || raw == "media" {
        return None;
    }
    parse_clock_value(raw).filter(|value| *value >= 0.0)
}
