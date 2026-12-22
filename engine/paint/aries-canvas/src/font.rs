//! CSS `font` shorthand parsing for Canvas 2D (`ctx.font = "italic 600 14px/1.2 Inter, sans-serif"`).
//!
//! The canvas `font` attribute accepts the CSS `font` shorthand without the system-font
//! keywords. Invalid values are ignored by the setter, so `ParsedFont::parse` returns `None`.

use crate::types::DEFAULT_FONT;

/// Font size used to resolve `em`/`%` units when the canvas has no styled parent (the reference engine uses the
/// canvas element's computed size, which is 10px for the context default and 16px for a bare
/// canvas element; we use the spec's default 10px).
const DEFAULT_PARENT_FONT_PX: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FontSlant {
    Normal,
    Italic,
    /// Oblique with an angle in degrees.
    Oblique(f32),
}

/// A validated `font` shorthand value.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedFont {
    pub slant: FontSlant,
    pub small_caps: bool,
    /// CSS weight, 1..=1000.
    pub weight: f32,
    /// CSS `font-stretch` percentage (100 = normal).
    pub stretch_percent: f32,
    pub size_px: f32,
    /// Raw CSS family list, for example `"Inter", sans-serif`.
    pub family: String,
}

impl Default for ParsedFont {
    fn default() -> Self {
        Self::parse(DEFAULT_FONT).expect("the default canvas font is valid")
    }
}

impl ParsedFont {
    pub fn parse(value: &str) -> Option<Self> {
        Self::parse_with_parent(value, DEFAULT_PARENT_FONT_PX)
    }

    pub fn parse_with_parent(value: &str, parent_px: f32) -> Option<Self> {
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        let mut slant = FontSlant::Normal;
        let mut small_caps = false;
        let mut weight = 400.0_f32;
        let mut stretch = 100.0_f32;
        let mut rest = value;
        // Up to four optional leading keywords, in any order; "normal" matches all of them.
        let mut seen = [false; 4];
        loop {
            let (token, after) = next_token(rest)?;
            let lower = token.to_ascii_lowercase();
            // The first token that can only be a size (or size/line-height) ends the prefix.
            if let Some(size_px) = parse_size_token(&lower, parent_px) {
                let family = after.trim();
                let family = normalize_family_list(family)?;
                return Some(Self {
                    slant,
                    small_caps,
                    weight,
                    stretch_percent: stretch,
                    size_px,
                    family,
                });
            }
            match lower.as_str() {
                "normal" => {}
                "italic" if !seen[0] => {
                    slant = FontSlant::Italic;
                    seen[0] = true;
                }
                "oblique" if !seen[0] => {
                    slant = FontSlant::Oblique(14.0);
                    seen[0] = true;
                    // Optional angle.
                    if let Some((angle, after_angle)) = next_token(after)
                        && let Some(degrees) = angle.strip_suffix("deg")
                        && let Ok(degrees) = degrees.parse::<f32>()
                    {
                        slant = FontSlant::Oblique(degrees.clamp(-90.0, 90.0));
                        rest = after_angle;
                        continue;
                    }
                }
                "small-caps" if !seen[1] => {
                    small_caps = true;
                    seen[1] = true;
                }
                "bold" if !seen[2] => {
                    weight = 700.0;
                    seen[2] = true;
                }
                "bolder" if !seen[2] => {
                    weight = 700.0;
                    seen[2] = true;
                }
                "lighter" if !seen[2] => {
                    weight = 300.0;
                    seen[2] = true;
                }
                "ultra-condensed" if !seen[3] => {
                    stretch = 50.0;
                    seen[3] = true;
                }
                "extra-condensed" if !seen[3] => {
                    stretch = 62.5;
                    seen[3] = true;
                }
                "condensed" if !seen[3] => {
                    stretch = 75.0;
                    seen[3] = true;
                }
                "semi-condensed" if !seen[3] => {
                    stretch = 87.5;
                    seen[3] = true;
                }
                "semi-expanded" if !seen[3] => {
                    stretch = 112.5;
                    seen[3] = true;
                }
                "expanded" if !seen[3] => {
                    stretch = 125.0;
                    seen[3] = true;
                }
                "extra-expanded" if !seen[3] => {
                    stretch = 150.0;
                    seen[3] = true;
                }
                "ultra-expanded" if !seen[3] => {
                    stretch = 200.0;
                    seen[3] = true;
                }
                other => {
                    // A bare number from 1 to 1000 is a weight.
                    let number = other.parse::<f32>().ok()?;
                    if seen[2] || !(1.0..=1000.0).contains(&number) {
                        return None;
                    }
                    weight = number;
                    seen[2] = true;
                }
            }
            rest = after;
        }
    }

    /// Canonical serialization, as the `font` getter returns it (as the reference engine serializes it).
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        match self.slant {
            FontSlant::Normal => {}
            FontSlant::Italic => out.push_str("italic "),
            FontSlant::Oblique(degrees) if degrees == 14.0 => out.push_str("oblique "),
            FontSlant::Oblique(degrees) => out.push_str(&format!("oblique {degrees}deg ")),
        }
        if self.small_caps {
            out.push_str("small-caps ");
        }
        if self.weight == 700.0 {
            out.push_str("bold ");
        } else if self.weight != 400.0 {
            out.push_str(&format!("{} ", self.weight));
        }
        if self.stretch_percent != 100.0 {
            out.push_str(&format!("{}% ", self.stretch_percent));
        }
        out.push_str(&format!("{}px {}", format_number(self.size_px), self.family));
        out
    }
}

fn format_number(value: f32) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        let text = format!("{value:.4}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// Splits off the first whitespace-delimited token.
fn next_token(input: &str) -> Option<(&str, &str)> {
    let input = input.trim_start();
    if input.is_empty() {
        return None;
    }
    let end = input
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(input.len());
    Some((&input[..end], &input[end..]))
}

/// Parses `<size>` or `<size>/<line-height>` and returns the size in CSS px.
fn parse_size_token(token: &str, parent_px: f32) -> Option<f32> {
    let size = token.split('/').next()?;
    let px = match size {
        "xx-small" => 9.0,
        "x-small" => 10.0,
        "small" => 13.0,
        "medium" => 16.0,
        "large" => 18.0,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        "smaller" => parent_px / 1.2,
        "larger" => parent_px * 1.2,
        _ => parse_length_px(size, parent_px)?,
    };
    // A size token may be followed by "/line-height" only when it has a unit (checked above).
    (px.is_finite() && px >= 0.0).then_some(px)
}

/// Parses a CSS length or percentage (relative to `font_px`) into px. Unitless zero is allowed.
pub fn parse_length_px(value: &str, font_px: f32) -> Option<f32> {
    let value = value.trim().to_ascii_lowercase();
    let split = value
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | 'e')) )
        .unwrap_or(value.len());
    // `e` is also the start of `em`/`ex`; retry without exponent handling when parsing fails.
    let (number, unit) = value.split_at(split);
    let number: f32 = match number.parse() {
        Ok(number) => number,
        Err(_) => {
            let split = value
                .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
                .unwrap_or(value.len());
            let (number, unit) = value.split_at(split);
            return length_with_unit(number.parse().ok()?, unit, font_px);
        }
    };
    length_with_unit(number, unit, font_px)
}

fn length_with_unit(number: f32, unit: &str, font_px: f32) -> Option<f32> {
    Some(match unit {
        "px" => number,
        "pt" => number * 4.0 / 3.0,
        "pc" => number * 16.0,
        "in" => number * 96.0,
        "cm" => number * 96.0 / 2.54,
        "mm" => number * 96.0 / 25.4,
        "q" => number * 96.0 / 101.6,
        "em" => number * font_px,
        "ex" => number * font_px * 0.5,
        "rem" => number * 16.0,
        "%" => number * font_px / 100.0,
        "" if number == 0.0 => 0.0,
        _ => return None,
    })
}

/// Validates a CSS font-family list and returns it with single spaces after commas.
fn normalize_family_list(list: &str) -> Option<String> {
    let list = list.trim();
    if list.is_empty() {
        return None;
    }
    let mut families = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in list.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => {
                quote = None;
                current.push(c);
            }
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quote = Some(ch);
                current.push(ch);
            }
            (None, ',') => {
                families.push(std::mem::take(&mut current));
            }
            (None, c) => current.push(c),
        }
    }
    if quote.is_some() {
        return None;
    }
    families.push(current);
    let mut out = Vec::with_capacity(families.len());
    for family in families {
        let family = family.trim();
        if family.is_empty() {
            return None;
        }
        out.push(family.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    Some(out.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_and_full_shorthands() {
        let font = ParsedFont::parse("10px sans-serif").unwrap();
        assert_eq!(font.size_px, 10.0);
        assert_eq!(font.family, "sans-serif");

        let font = ParsedFont::parse("italic small-caps 600 12pt/1.5 \"Fira Sans\",  Arial").unwrap();
        assert_eq!(font.slant, FontSlant::Italic);
        assert!(font.small_caps);
        assert_eq!(font.weight, 600.0);
        assert_eq!(font.size_px, 16.0);
        assert_eq!(font.family, "\"Fira Sans\", Arial");
    }

    #[test]
    fn rejects_invalid_values() {
        assert!(ParsedFont::parse("").is_none());
        assert!(ParsedFont::parse("bold").is_none());
        assert!(ParsedFont::parse("12px").is_none());
        assert!(ParsedFont::parse("garbage 12px serif").is_none());
        assert!(ParsedFont::parse("1px 'unterminated").is_none());
    }

    #[test]
    fn serializes_canonically() {
        let font = ParsedFont::parse("bold 1.5em serif").unwrap();
        assert_eq!(font.serialize(), "bold 15px serif");
    }

    #[test]
    fn parses_lengths() {
        assert_eq!(parse_length_px("2px", 10.0), Some(2.0));
        assert_eq!(parse_length_px("1em", 12.0), Some(12.0));
        assert_eq!(parse_length_px("3", 12.0), None);
    }
}
