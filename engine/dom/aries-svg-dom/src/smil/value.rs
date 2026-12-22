//! Typed animation values: parsing, interpolation, addition, serialization.
//!
//! The animation engine does not know the type of an attribute. It parses
//! each `values` entry into the first of these shapes that fits (number with
//! unit, number list, colour, path data) and falls back to plain text, which
//! can only be animated discretely. Two values of different shape are
//! discrete too, as SVG Animations requires for non-interpolable pairs.

use std::fmt::Write as _;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// A number with an optional unit suffix (`10`, `2em`, `50%`).
    Number(f64, String),
    /// Whitespace/comma separated numbers (points, viewBox, number lists).
    List(Vec<f64>),
    /// sRGB channels 0..255 and alpha 0..1 (not premultiplied).
    Color([f64; 4]),
    Path(PathValue),
    Text(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PathValue {
    /// `(command letter, arguments)`; letter case is kept (relative/absolute).
    pub commands: Vec<(char, Vec<f64>)>,
}

impl Value {
    /// Parses `text`. `is_path` hints that the attribute is path data (`d`),
    /// which otherwise looks like arbitrary text.
    pub fn parse(text: &str, is_path: bool) -> Value {
        let text = text.trim();
        if is_path {
            if let Some(path) = PathValue::parse(text) {
                return Value::Path(path);
            }
        }
        if let Some((number, unit)) = parse_number_with_unit(text) {
            return Value::Number(number, unit);
        }
        if let Some(color) = parse_color(text) {
            return Value::Color(color);
        }
        if let Some(list) = parse_number_list(text) {
            return Value::List(list);
        }
        Value::Text(text.to_owned())
    }

    pub fn serialize(&self) -> String {
        match self {
            Value::Number(number, unit) => format!("{}{}", fmt_number(*number), unit),
            Value::List(items) => items
                .iter()
                .map(|n| fmt_number(*n))
                .collect::<Vec<_>>()
                .join(" "),
            Value::Color([r, g, b, a]) => {
                let channel = |v: f64| v.round().clamp(0.0, 255.0) as u8;
                if (*a - 1.0).abs() < 1e-4 {
                    format!("rgb({}, {}, {})", channel(*r), channel(*g), channel(*b))
                } else {
                    format!(
                        "rgba({}, {}, {}, {})",
                        channel(*r),
                        channel(*g),
                        channel(*b),
                        fmt_number(a.clamp(0.0, 1.0))
                    )
                }
            }
            Value::Path(path) => path.serialize(),
            Value::Text(text) => text.clone(),
        }
    }

    /// True when `self` and `other` can be interpolated or added.
    pub fn compatible(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Number(_, a), Value::Number(_, b)) => units_match(a, b),
            (Value::List(a), Value::List(b)) => a.len() == b.len(),
            (Value::Color(_), Value::Color(_)) => true,
            (Value::Path(a), Value::Path(b)) => a.same_structure(b),
            _ => false,
        }
    }

    /// `self + (other - self) * t`. Incompatible values switch at t = 0.5
    /// (callers that want a strict discrete mode do not call this).
    pub fn lerp(&self, other: &Value, t: f64) -> Value {
        if !self.compatible(other) {
            return if t < 0.5 { self.clone() } else { other.clone() };
        }
        match (self, other) {
            (Value::Number(a, ua), Value::Number(b, ub)) => {
                Value::Number(a + (b - a) * t, pick_unit(*a, ua, ub))
            }
            (Value::List(a), Value::List(b)) => {
                Value::List(a.iter().zip(b).map(|(x, y)| x + (y - x) * t).collect())
            }
            (Value::Color(a), Value::Color(b)) => {
                let mut out = [0.0; 4];
                for i in 0..4 {
                    out[i] = a[i] + (b[i] - a[i]) * t;
                }
                Value::Color(out)
            }
            (Value::Path(a), Value::Path(b)) => Value::Path(a.lerp(b, t)),
            _ => other.clone(),
        }
    }

    /// `self + other`, used for `additive="sum"` and `accumulate="sum"`.
    /// Text and mismatched shapes cannot be added: the later value wins.
    pub fn add(&self, other: &Value) -> Value {
        if !self.compatible(other) {
            return other.clone();
        }
        match (self, other) {
            (Value::Number(a, ua), Value::Number(b, ub)) => {
                Value::Number(a + b, pick_unit(*a, ua, ub))
            }
            (Value::List(a), Value::List(b)) => {
                Value::List(a.iter().zip(b).map(|(x, y)| x + y).collect())
            }
            (Value::Color(a), Value::Color(b)) => {
                let mut out = [0.0; 4];
                for i in 0..3 {
                    out[i] = (a[i] + b[i]).clamp(0.0, 255.0);
                }
                out[3] = (a[3] + b[3]).clamp(0.0, 1.0);
                Value::Color(out)
            }
            (Value::Path(a), Value::Path(b)) => Value::Path(a.add(b)),
            _ => other.clone(),
        }
    }

    /// `self * factor`, used to accumulate repeat iterations.
    pub fn scale(&self, factor: f64) -> Value {
        match self {
            Value::Number(a, u) => Value::Number(a * factor, u.clone()),
            Value::List(a) => Value::List(a.iter().map(|x| x * factor).collect()),
            Value::Color([r, g, b, a]) => Value::Color([r * factor, g * factor, b * factor, a * factor]),
            Value::Path(p) => Value::Path(p.scale(factor)),
            Value::Text(_) => self.clone(),
        }
    }

    /// The additive identity of the same shape (used by `by` animation).
    pub fn zero_like(&self) -> Value {
        self.scale(0.0)
    }

    /// Distance used for `calcMode="paced"`. `None` when the shape has no
    /// meaningful distance (the caller then treats the mode as linear).
    pub fn distance(&self, other: &Value) -> Option<f64> {
        match (self, other) {
            (Value::Number(a, ua), Value::Number(b, ub)) if units_match(ua, ub) => {
                Some((a - b).abs())
            }
            (Value::List(a), Value::List(b)) if a.len() == b.len() => {
                Some(a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f64>().sqrt())
            }
            (Value::Color(a), Value::Color(b)) => Some(
                a.iter()
                    .zip(b)
                    .map(|(x, y)| (x - y) * (x - y))
                    .sum::<f64>()
                    .sqrt(),
            ),
            _ => None,
        }
    }
}

fn units_match(a: &str, b: &str) -> bool {
    a == b || a.is_empty() || b.is_empty()
}

/// Unit of the result: an explicit unit wins over an empty one. A bare `0`
/// has no unit of its own, so it adopts the other side's unit.
fn pick_unit(_first: f64, a: &str, b: &str) -> String {
    if a.is_empty() { b.to_owned() } else { a.to_owned() }
}

pub fn fmt_number(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_owned();
    }
    let rounded = (value * 1e6).round() / 1e6;
    if rounded == 0.0 {
        return "0".to_owned();
    }
    let mut text = String::new();
    let _ = write!(text, "{rounded}");
    text
}

/// `12`, `-1.5e2`, `3px`, `50%`. Returns the number and the unit text.
pub fn parse_number_with_unit(text: &str) -> Option<(f64, String)> {
    let (end, number) = scan_number(text.as_bytes(), 0)?;
    let unit = &text[end..];
    let unit_ok = unit.is_empty()
        || unit == "%"
        || (unit.len() <= 4 && unit.bytes().all(|b| b.is_ascii_alphabetic()));
    // Reject things like `10 20` (a list) or `1e` (junk).
    unit_ok.then(|| (number, unit.to_owned()))
}

/// Two or more numbers separated by whitespace and/or commas.
pub fn parse_number_list(text: &str) -> Option<Vec<f64>> {
    parse_numbers(text).filter(|items| items.len() >= 2)
}

/// One or more numbers separated by whitespace and/or commas.
pub fn parse_numbers(text: &str) -> Option<Vec<f64>> {
    let bytes = text.as_bytes();
    let mut items = Vec::new();
    let mut index = 0;
    loop {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b',') {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let (end, number) = scan_number(bytes, index)?;
        items.push(number);
        index = end;
    }
    (!items.is_empty()).then_some(items)
}

/// Scans one number starting at `start`; returns the end index and the value.
fn scan_number(bytes: &[u8], start: usize) -> Option<(usize, f64)> {
    let mut index = start;
    if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
        index += 1;
    }
    let digits_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    let mut digits = index - digits_start;
    if index < bytes.len() && bytes[index] == b'.' {
        let fraction_start = index + 1;
        let mut fraction_end = fraction_start;
        while fraction_end < bytes.len() && bytes[fraction_end].is_ascii_digit() {
            fraction_end += 1;
        }
        digits += fraction_end - fraction_start;
        index = fraction_end;
    }
    if digits == 0 {
        return None;
    }
    if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
        let mut exp = index + 1;
        if exp < bytes.len() && (bytes[exp] == b'+' || bytes[exp] == b'-') {
            exp += 1;
        }
        let exp_digits = exp;
        while exp < bytes.len() && bytes[exp].is_ascii_digit() {
            exp += 1;
        }
        // `1em` is a unit, not an exponent: only take the exponent when digits follow.
        if exp > exp_digits {
            index = exp;
        }
    }
    let text = std::str::from_utf8(&bytes[start..index]).ok()?;
    let value: f64 = text.parse().ok()?;
    value.is_finite().then_some((index, value))
}

pub fn parse_color(text: &str) -> Option<[f64; 4]> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok().map(f64::from);
        let single = |i: usize| {
            u8::from_str_radix(&hex[i..i + 1], 16)
                .ok()
                .map(|v| f64::from(v * 17))
        };
        return match hex.len() {
            3 => Some([single(0)?, single(1)?, single(2)?, 1.0]),
            4 => Some([single(0)?, single(1)?, single(2)?, single(3)? / 255.0]),
            6 => Some([pair(0)?, pair(2)?, pair(4)?, 1.0]),
            8 => Some([pair(0)?, pair(2)?, pair(4)?, pair(6)? / 255.0]),
            _ => None,
        };
    }
    let lower = text.to_ascii_lowercase();
    for prefix in ["rgba(", "rgb("] {
        if let Some(inner) = lower.strip_prefix(prefix).and_then(|r| r.strip_suffix(')')) {
            let parts: Vec<&str> = inner
                .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() != 3 && parts.len() != 4 {
                return None;
            }
            let channel = |p: &str| -> Option<f64> {
                match p.strip_suffix('%') {
                    Some(percent) => Some(percent.parse::<f64>().ok()? * 2.55),
                    None => p.parse::<f64>().ok(),
                }
            };
            let alpha = match parts.get(3) {
                Some(p) => match p.strip_suffix('%') {
                    Some(percent) => percent.parse::<f64>().ok()? / 100.0,
                    None => p.parse::<f64>().ok()?,
                },
                None => 1.0,
            };
            return Some([
                channel(parts[0])?.clamp(0.0, 255.0),
                channel(parts[1])?.clamp(0.0, 255.0),
                channel(parts[2])?.clamp(0.0, 255.0),
                alpha.clamp(0.0, 1.0),
            ]);
        }
    }
    named_color(&lower).map(|[r, g, b]| [f64::from(r), f64::from(g), f64::from(b), 1.0])
}

/// The CSS colour keywords that appear in real SVG animation. Anything else
/// stays text and animates discretely.
fn named_color(name: &str) -> Option<[u8; 3]> {
    Some(match name {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "lime" => [0, 255, 0],
        "green" => [0, 128, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "cyan" | "aqua" => [0, 255, 255],
        "magenta" | "fuchsia" => [255, 0, 255],
        "gray" | "grey" => [128, 128, 128],
        "silver" => [192, 192, 192],
        "maroon" => [128, 0, 0],
        "olive" => [128, 128, 0],
        "navy" => [0, 0, 128],
        "purple" => [128, 0, 128],
        "teal" => [0, 128, 128],
        "orange" => [255, 165, 0],
        "pink" => [255, 192, 203],
        "brown" => [165, 42, 42],
        "gold" => [255, 215, 0],
        "indigo" => [75, 0, 130],
        "violet" => [238, 130, 238],
        "crimson" => [220, 20, 60],
        "tomato" => [255, 99, 71],
        "coral" => [255, 127, 80],
        "salmon" => [250, 128, 114],
        "khaki" => [240, 230, 140],
        "skyblue" => [135, 206, 235],
        "steelblue" => [70, 130, 180],
        "royalblue" => [65, 105, 225],
        "dodgerblue" => [30, 144, 255],
        "lightblue" => [173, 216, 230],
        "lightgreen" => [144, 238, 144],
        "darkgreen" => [0, 100, 0],
        "darkblue" => [0, 0, 139],
        "darkred" => [139, 0, 0],
        "lightgray" | "lightgrey" => [211, 211, 211],
        "darkgray" | "darkgrey" => [169, 169, 169],
        _ => return None,
    })
}

impl PathValue {
    pub fn parse(text: &str) -> Option<PathValue> {
        let bytes = text.as_bytes();
        let mut commands: Vec<(char, Vec<f64>)> = Vec::new();
        let mut index = 0;
        let skip = |index: &mut usize| {
            while *index < bytes.len()
                && (bytes[*index].is_ascii_whitespace() || bytes[*index] == b',')
            {
                *index += 1;
            }
        };
        skip(&mut index);
        while index < bytes.len() {
            let letter = bytes[index] as char;
            if !letter.is_ascii_alphabetic() {
                return None;
            }
            index += 1;
            let lower = letter.to_ascii_lowercase();
            let arity = match lower {
                'm' | 'l' | 't' => 2,
                'h' | 'v' => 1,
                'c' => 6,
                's' | 'q' => 4,
                'a' => 7,
                'z' => 0,
                _ => return None,
            };
            let mut groups = 0;
            loop {
                skip(&mut index);
                if arity == 0 || index >= bytes.len() || bytes[index].is_ascii_alphabetic() {
                    break;
                }
                // Implicit repetition: each group becomes its own command so
                // structures compare element by element.
                let mut args = Vec::with_capacity(arity);
                for position in 0..arity {
                    skip(&mut index);
                    // Arc flags are single characters and may be glued together.
                    if lower == 'a' && (position == 3 || position == 4) {
                        match bytes.get(index) {
                            Some(b'0') => args.push(0.0),
                            Some(b'1') => args.push(1.0),
                            _ => return None,
                        }
                        index += 1;
                        continue;
                    }
                    let (end, number) = scan_number(bytes, index)?;
                    args.push(number);
                    index = end;
                }
                let command = if groups > 0 {
                    match lower {
                        'm' => {
                            if letter == 'm' { 'l' } else { 'L' }
                        }
                        _ => letter,
                    }
                } else {
                    letter
                };
                commands.push((command, args));
                groups += 1;
            }
            if arity == 0 {
                commands.push((letter, Vec::new()));
            } else if groups == 0 {
                return None;
            }
        }
        (!commands.is_empty()).then_some(PathValue { commands })
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        for (letter, args) in &self.commands {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push(*letter);
            for (position, arg) in args.iter().enumerate() {
                out.push(' ');
                let is_flag = letter.eq_ignore_ascii_case(&'a') && (position == 3 || position == 4);
                if is_flag {
                    out.push(if *arg >= 0.5 { '1' } else { '0' });
                } else {
                    out.push_str(&fmt_number(*arg));
                }
            }
        }
        out
    }

    pub fn same_structure(&self, other: &PathValue) -> bool {
        self.commands.len() == other.commands.len()
            && self
                .commands
                .iter()
                .zip(&other.commands)
                .all(|(a, b)| a.0 == b.0 && a.1.len() == b.1.len())
    }

    fn map2(&self, other: &PathValue, f: impl Fn(f64, f64) -> f64) -> PathValue {
        PathValue {
            commands: self
                .commands
                .iter()
                .zip(&other.commands)
                .map(|((letter, a), (_, b))| {
                    let is_arc = letter.eq_ignore_ascii_case(&'a');
                    let args = a
                        .iter()
                        .zip(b)
                        .enumerate()
                        .map(|(position, (x, y))| {
                            if is_arc && (position == 3 || position == 4) {
                                // Arc flags cannot be fractional: switch halfway.
                                f(*x, *y).round().clamp(0.0, 1.0)
                            } else {
                                f(*x, *y)
                            }
                        })
                        .collect();
                    (*letter, args)
                })
                .collect(),
        }
    }

    pub fn lerp(&self, other: &PathValue, t: f64) -> PathValue {
        self.map2(other, |a, b| a + (b - a) * t)
    }

    pub fn add(&self, other: &PathValue) -> PathValue {
        self.map2(other, |a, b| a + b)
    }

    pub fn scale(&self, factor: f64) -> PathValue {
        PathValue {
            commands: self
                .commands
                .iter()
                .map(|(letter, args)| {
                    let is_arc = letter.eq_ignore_ascii_case(&'a');
                    let args = args
                        .iter()
                        .enumerate()
                        .map(|(position, a)| {
                            if is_arc && (position == 3 || position == 4) {
                                *a
                            } else {
                                a * factor
                            }
                        })
                        .collect();
                    (*letter, args)
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_units() {
        let a = Value::parse("10px", false);
        let b = Value::parse("20px", false);
        assert_eq!(a.lerp(&b, 0.5).serialize(), "15px");
        assert_eq!(Value::parse("1em", false), Value::Number(1.0, "em".into()));
    }

    #[test]
    fn colors_lerp() {
        let a = Value::parse("#000000", false);
        let b = Value::parse("rgb(100, 200, 50)", false);
        assert_eq!(a.lerp(&b, 0.5).serialize(), "rgb(50, 100, 25)");
    }

    #[test]
    fn paths_lerp() {
        let a = Value::parse("M0 0 L10 10", true);
        let b = Value::parse("M10 10 L20 20", true);
        assert_eq!(a.lerp(&b, 0.5).serialize(), "M 5 5 L 15 15");
    }

    #[test]
    fn lists() {
        let a = Value::parse("0 0 10 10", false);
        let b = Value::parse("10,10,20,20", false);
        assert_eq!(a.lerp(&b, 0.5).serialize(), "5 5 15 15");
    }
}
