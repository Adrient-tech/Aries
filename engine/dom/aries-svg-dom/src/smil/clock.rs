//! SMIL clock values and begin/end timing specifications
//! (SVG Animations, "Attributes to control the timing of the animation").

/// One entry of a `begin` or `end` list.
#[derive(Clone, Debug, PartialEq)]
pub enum TimeSpec {
    /// A plain offset from the document begin, in seconds.
    Offset(f64),
    /// `id.begin + offset` or `id.end + offset`.
    Syncbase {
        id: String,
        end: bool,
        offset: f64,
    },
    /// `[id.]event + offset`. `target: None` means the animation's target element.
    Event {
        target: Option<String>,
        name: String,
        offset: f64,
    },
    /// `[id.]repeat(n) + offset`: fires on the n-th repeat of the element.
    Repeat {
        id: Option<String>,
        count: u32,
        offset: f64,
    },
    /// `accessKey(c) + offset`.
    AccessKey { key: char, offset: f64 },
    /// `indefinite`: only `beginElement()`/`endElement()` or a hyperlink start it.
    Indefinite,
}

impl TimeSpec {
    /// True when the instance time depends on something that happens later
    /// (an event, another animation or a script call).
    pub fn is_dynamic(&self) -> bool {
        !matches!(self, TimeSpec::Offset(_) | TimeSpec::Indefinite)
    }
}

/// Parses a SMIL clock value: full (`hh:mm:ss.f`), partial (`mm:ss.f`) or a
/// timecount (`3.5h`, `10min`, `2s`, `250ms`, bare number = seconds).
/// A leading sign is accepted (used by offsets).
pub fn parse_clock_value(raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let (sign, body) = match text.as_bytes()[0] {
        b'+' => (1.0, text[1..].trim_start()),
        b'-' => (-1.0, text[1..].trim_start()),
        _ => (1.0, text),
    };
    if body.is_empty() {
        return None;
    }
    let value = if body.contains(':') {
        parse_colon_clock(body)?
    } else {
        parse_timecount(body)?
    };
    value.is_finite().then_some(sign * value)
}

fn parse_colon_clock(body: &str) -> Option<f64> {
    let parts: Vec<&str> = body.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (hours, minutes, seconds) = if parts.len() == 3 {
        if !digits(parts[0]) || !digits(parts[1]) {
            return None;
        }
        (parts[0].parse::<f64>().ok()?, parts[1].parse::<f64>().ok()?, parts[2])
    } else {
        if !digits(parts[0]) {
            return None;
        }
        (0.0, parts[0].parse::<f64>().ok()?, parts[1])
    };
    if minutes >= 60.0 && parts.len() == 3 {
        return None;
    }
    let seconds = parse_plain_number(seconds)?;
    if seconds >= 60.0 {
        return None;
    }
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

fn parse_timecount(body: &str) -> Option<f64> {
    let (number, scale) = if let Some(rest) = body.strip_suffix("ms") {
        (rest, 0.001)
    } else if let Some(rest) = body.strip_suffix("min") {
        (rest, 60.0)
    } else if let Some(rest) = body.strip_suffix('h') {
        (rest, 3600.0)
    } else if let Some(rest) = body.strip_suffix('s') {
        (rest, 1.0)
    } else {
        (body, 1.0)
    };
    Some(parse_plain_number(number.trim_end())? * scale)
}

/// Unsigned decimal number (`12`, `1.5`, `.5`). No exponents: SMIL clock
/// values do not allow them.
fn parse_plain_number(text: &str) -> Option<f64> {
    if text.is_empty() || text == "." {
        return None;
    }
    let mut seen_dot = false;
    for byte in text.bytes() {
        match byte {
            b'0'..=b'9' => {}
            b'.' if !seen_dot => seen_dot = true,
            _ => return None,
        }
    }
    text.parse::<f64>().ok()
}

/// Parses a `begin` / `end` attribute. Entries that are unsupported
/// (`wallclock(...)`) or malformed make the whole list invalid, as the
/// specification asks for an attribute error.
pub fn parse_time_list(raw: &str) -> Option<Vec<TimeSpec>> {
    let mut specs = Vec::new();
    for item in raw.split(';') {
        let item = item.trim();
        if item.is_empty() {
            // A trailing ';' is tolerated, an empty value is not.
            continue;
        }
        specs.push(parse_time_spec(item)?);
    }
    (!specs.is_empty()).then_some(specs)
}

fn parse_time_spec(item: &str) -> Option<TimeSpec> {
    if let Some(value) = parse_clock_value(item) {
        return Some(TimeSpec::Offset(value));
    }
    if item == "indefinite" {
        return Some(TimeSpec::Indefinite);
    }
    if item.starts_with("wallclock(") {
        return None;
    }
    let (base, offset) = split_offset(item)?;
    let base = base.trim();
    if base.is_empty() {
        return None;
    }
    if let Some(inner) = base.strip_prefix("accessKey(") {
        let inner = inner.strip_suffix(')')?;
        let mut chars = inner.chars();
        let key = chars.next()?;
        return chars.next().is_none().then_some(TimeSpec::AccessKey { key, offset });
    }
    let (id, rest) = match last_unescaped_dot(base) {
        Some(index) => (Some(unescape_id(&base[..index])), &base[index + 1..]),
        None => (None, base),
    };
    if let Some(count) = rest
        .strip_prefix("repeat(")
        .and_then(|inner| inner.strip_suffix(')'))
    {
        return Some(TimeSpec::Repeat {
            id,
            count: count.trim().parse().ok()?,
            offset,
        });
    }
    match (id, rest) {
        (Some(id), "begin") => Some(TimeSpec::Syncbase {
            id,
            end: false,
            offset,
        }),
        (Some(id), "end") => Some(TimeSpec::Syncbase {
            id,
            end: true,
            offset,
        }),
        (target, name) if is_event_name(name) => Some(TimeSpec::Event {
            target,
            name: name.to_owned(),
            offset,
        }),
        _ => None,
    }
}

fn is_event_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':' || c == '-')
}

/// Splits `base +offset` into the base text and the signed offset. Ids may
/// contain `-`, so the sign is only looked for after the last `.` of the base.
fn split_offset(item: &str) -> Option<(&str, f64)> {
    let search_from = last_unescaped_dot(item).map_or(0, |index| index + 1);
    let bytes = item.as_bytes();
    for index in search_from..bytes.len() {
        if (bytes[index] == b'+' || bytes[index] == b'-') && index > 0 {
            let offset = parse_clock_value(&item[index..])?;
            return Some((&item[..index], offset));
        }
    }
    Some((item, 0.0))
}

fn last_unescaped_dot(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..bytes.len())
        .rev()
        .find(|&i| bytes[i] == b'.' && (i == 0 || bytes[i - 1] != b'\\'))
}

fn unescape_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    let mut chars = id.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_values() {
        assert_eq!(parse_clock_value("2s"), Some(2.0));
        assert_eq!(parse_clock_value("250ms"), Some(0.25));
        assert_eq!(parse_clock_value("1min"), Some(60.0));
        assert_eq!(parse_clock_value("00:01:30"), Some(90.0));
        assert_eq!(parse_clock_value("01:30.5"), Some(90.5));
        assert_eq!(parse_clock_value("-1.5"), Some(-1.5));
        assert_eq!(parse_clock_value("abc"), None);
    }

    #[test]
    fn time_lists() {
        let list = parse_time_list("0s; a-b.end + 1s; click; svg1.mouseover-2s; indefinite").unwrap();
        assert_eq!(list[0], TimeSpec::Offset(0.0));
        assert_eq!(
            list[1],
            TimeSpec::Syncbase {
                id: "a-b".into(),
                end: true,
                offset: 1.0
            }
        );
        assert_eq!(
            list[2],
            TimeSpec::Event {
                target: None,
                name: "click".into(),
                offset: 0.0
            }
        );
        assert_eq!(
            list[3],
            TimeSpec::Event {
                target: Some("svg1".into()),
                name: "mouseover".into(),
                offset: -2.0
            }
        );
        assert_eq!(list[4], TimeSpec::Indefinite);
    }
}
