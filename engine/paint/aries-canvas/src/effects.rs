//! Canvas shadows and the `filter` attribute grammar.
//!
//! Filter functions are executed by the engine's CSS filter implementation (the same code that
//! runs `filter:` on elements); this module only parses the canvas string. Shadows are drawn
//! here on premultiplied pixels.

use crate::color::parse_css_color_rgba;
use crate::font::parse_length_px;

/// Canvas shadow parameters. `blur` is the `shadowBlur` value; the Gaussian sigma is half of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    /// Straight RGBA8.
    pub color: [u8; 4],
    pub blur: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

impl Shadow {
    /// Shadows are drawn only when the color is not fully transparent and there is a blur or offset.
    pub fn is_visible(&self) -> bool {
        self.color[3] != 0 && (self.blur != 0.0 || self.offset_x != 0.0 || self.offset_y != 0.0)
    }
}

/// Builds the premultiplied shadow of a premultiplied `layer`: its alpha, shifted by the offset,
/// blurred with sigma `blur / 2` and tinted with the shadow color.
pub fn shadow_layer(layer: &[u8], width: u32, height: u32, shadow: &Shadow) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let dx = shadow.offset_x.round() as i64;
    let dy = shadow.offset_y.round() as i64;
    let mut alpha = vec![0.0_f32; w * h];
    for y in 0..h {
        let ty = y as i64 + dy;
        if ty < 0 || ty >= h as i64 {
            continue;
        }
        for x in 0..w {
            let tx = x as i64 + dx;
            if tx < 0 || tx >= w as i64 {
                continue;
            }
            alpha[ty as usize * w + tx as usize] = f32::from(layer[(y * w + x) * 4 + 3]);
        }
    }
    gaussian_blur_plane(&mut alpha, w, h, shadow.blur / 2.0);
    let color = shadow.color.map(f32::from);
    let mut out = vec![0u8; w * h * 4];
    for (i, a) in alpha.iter().enumerate() {
        // Shadow color modulated by the blurred coverage, premultiplied.
        let coverage = (a / 255.0).clamp(0.0, 1.0);
        let alpha = color[3] / 255.0 * coverage;
        if alpha <= 0.0 {
            continue;
        }
        for k in 0..3 {
            out[i * 4 + k] = (color[k] / 255.0 * alpha * 255.0 + 0.5) as u8;
        }
        out[i * 4 + 3] = (alpha * 255.0 + 0.5) as u8;
    }
    out
}

/// Gaussian blur with the standard approximation: for `sigma >= 2` three box blurs of width
/// `d = floor(sigma * 3 * sqrt(2 * pi) / 4 + 0.5)` (offset boxes when `d` is even), otherwise a
/// sampled Gaussian kernel of radius `3 * sigma`.
pub fn gaussian_blur_plane(plane: &mut [f32], width: usize, height: usize, sigma: f32) {
    if !(sigma > 0.0) || width == 0 || height == 0 {
        return;
    }
    if sigma >= 2.0 {
        let d = (sigma * 3.0 * (2.0 * std::f32::consts::PI).sqrt() / 4.0 + 0.5).floor() as usize;
        let passes: [(usize, isize); 3] = if d % 2 == 1 {
            let r = (d / 2) as isize;
            [(d, r), (d, r), (d, r)]
        } else {
            // Two boxes of size d centered on the pixel's right then left edge, then d + 1.
            let r = (d / 2) as isize;
            [(d, r), (d, r - 1), (d + 1, r)]
        };
        let mut scratch = vec![0.0_f32; plane.len()];
        for (size, left) in passes {
            box_pass(plane, &mut scratch, width, height, size, left, true);
            box_pass(&scratch.clone(), plane, width, height, size, left, false);
        }
        return;
    }
    let radius = (sigma * 3.0).ceil().max(1.0) as usize;
    let mut kernel: Vec<f32> = (0..=2 * radius)
        .map(|i| {
            let d = i as f32 - radius as f32;
            (-(d * d) / (2.0 * sigma * sigma)).exp()
        })
        .collect();
    let sum: f32 = kernel.iter().sum();
    kernel.iter_mut().for_each(|k| *k /= sum);
    let mut scratch = vec![0.0_f32; plane.len()];
    for y in 0..height {
        for x in 0..width {
            let mut acc = 0.0;
            for (k, weight) in kernel.iter().enumerate() {
                let sx = x as isize + k as isize - radius as isize;
                if sx >= 0 && (sx as usize) < width {
                    acc += plane[y * width + sx as usize] * weight;
                }
            }
            scratch[y * width + x] = acc;
        }
    }
    for x in 0..width {
        for y in 0..height {
            let mut acc = 0.0;
            for (k, weight) in kernel.iter().enumerate() {
                let sy = y as isize + k as isize - radius as isize;
                if sy >= 0 && (sy as usize) < height {
                    acc += scratch[sy as usize * width + x] * weight;
                }
            }
            plane[y * width + x] = acc;
        }
    }
}

/// One box pass. `left` is how many samples before the pixel the window starts.
fn box_pass(
    source: &[f32],
    target: &mut [f32],
    width: usize,
    height: usize,
    size: usize,
    left: isize,
    horizontal: bool,
) {
    let (lines, length) = if horizontal { (height, width) } else { (width, height) };
    let index = |line: usize, i: usize| {
        if horizontal {
            line * width + i
        } else {
            i * width + line
        }
    };
    let scale = 1.0 / size as f32;
    for line in 0..lines {
        let mut sum = 0.0_f32;
        let start = -left;
        for k in start..start + size as isize {
            if k >= 0 && (k as usize) < length {
                sum += source[index(line, k as usize)];
            }
        }
        for i in 0..length {
            target[index(line, i)] = sum * scale;
            let leaving = i as isize - left;
            let entering = leaving + size as isize;
            if leaving >= 0 && (leaving as usize) < length {
                sum -= source[index(line, leaving as usize)];
            }
            if entering >= 0 && (entering as usize) < length {
                sum += source[index(line, entering as usize)];
            }
        }
    }
}

/// One function of a canvas `filter` list.
#[derive(Clone, Debug, PartialEq)]
pub enum FilterFn {
    /// Gaussian blur with this standard deviation in px.
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    /// Radians.
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    /// `drop-shadow(dx dy [blur] [color])`; color is straight float RGBA.
    DropShadow {
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        color: [f32; 4],
    },
    /// `url(...)`: the raw CSS token, resolved against the document by the caller.
    Url(String),
}

impl FilterFn {
    /// Extra pixels around the source the filter can paint into.
    pub fn outset(&self) -> f32 {
        match self {
            Self::Blur(sigma) => sigma * 3.0,
            Self::DropShadow {
                offset_x,
                offset_y,
                blur,
                ..
            } => blur * 3.0 + offset_x.abs().max(offset_y.abs()),
            // A referenced SVG filter can paint anywhere in its region.
            Self::Url(_) => f32::INFINITY,
            _ => 0.0,
        }
    }
}

/// Splits `name(args)` items at top level, honoring nested parentheses and quotes.
fn split_functions(value: &str) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut chars = value.char_indices().peekable();
    let bytes = value;
    while let Some(&(start, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        let mut open = None;
        for (i, c) in chars.by_ref() {
            if c == '(' {
                open = Some(i);
                break;
            }
        }
        let open = open?;
        let name = bytes[start..open].trim().to_ascii_lowercase();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return None;
        }
        let mut depth = 1;
        let mut quote: Option<char> = None;
        let mut close = None;
        for (i, c) in chars.by_ref() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some(_), _) => {}
                (None, '"' | '\'') => quote = Some(c),
                (None, '(') => depth += 1,
                (None, ')') => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close?;
        out.push((name, bytes[open + 1..close].trim().to_owned()));
    }
    Some(out)
}

/// Splits on top-level whitespace (so `rgb(1, 2, 3)` stays one token).
fn split_tokens(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut depth = 0;
    for c in value.chars() {
        match c {
            '(' => {
                depth += 1;
                current.push(c);
            }
            ')' => {
                depth -= 1;
                current.push(c);
            }
            c if c.is_whitespace() && depth == 0 => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Parses a canvas `filter` value. `none` gives an empty list; invalid syntax gives `None` so
/// the setter keeps the previous value. Lengths in `em` resolve against `font_px`.
pub fn parse_filter_list(value: &str, font_px: f32) -> Option<Vec<FilterFn>> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let mut filters = Vec::new();
    for (name, argument) in split_functions(value)? {
        let argument = argument.as_str();
        let amount = |default: f32| -> Option<f32> {
            if argument.is_empty() {
                return Some(default);
            }
            if let Some(percent) = argument.strip_suffix('%') {
                return percent.trim().parse::<f32>().ok().map(|v| v / 100.0);
            }
            argument.parse::<f32>().ok()
        };
        let filter = match name.as_str() {
            "blur" => FilterFn::Blur(if argument.is_empty() {
                0.0
            } else {
                parse_length_px(argument, font_px).filter(|v| *v >= 0.0)?
            }),
            "brightness" => FilterFn::Brightness(amount(1.0)?.max(0.0)),
            "contrast" => FilterFn::Contrast(amount(1.0)?.max(0.0)),
            "grayscale" => FilterFn::Grayscale(amount(1.0)?.clamp(0.0, 1.0)),
            "invert" => FilterFn::Invert(amount(1.0)?.clamp(0.0, 1.0)),
            "opacity" => FilterFn::Opacity(amount(1.0)?.clamp(0.0, 1.0)),
            "saturate" => FilterFn::Saturate(amount(1.0)?.max(0.0)),
            "sepia" => FilterFn::Sepia(amount(1.0)?.clamp(0.0, 1.0)),
            "hue-rotate" => FilterFn::HueRotate(parse_angle_degrees(argument)?.to_radians()),
            "drop-shadow" => parse_drop_shadow(argument, font_px)?,
            "url" => FilterFn::Url(format!("url({argument})")),
            _ => return None,
        };
        filters.push(filter);
    }
    (!filters.is_empty()).then_some(filters)
}

fn parse_drop_shadow(argument: &str, font_px: f32) -> Option<FilterFn> {
    let mut lengths = Vec::new();
    let mut color = None;
    let mut lengths_before_color = 0;
    for token in split_tokens(argument) {
        if let Some(px) = parse_length_px(&token, font_px) {
            // The lengths form one group: a color may come before or after it, not inside.
            if color.is_some() && lengths_before_color > 0 {
                return None;
            }
            lengths.push(px);
        } else if color.is_none() {
            color = Some(parse_css_color_rgba(&token)?);
            lengths_before_color = lengths.len();
        } else {
            return None;
        }
    }
    let (offset_x, offset_y, blur) = match lengths.as_slice() {
        [x, y] => (*x, *y, 0.0),
        [x, y, b] if *b >= 0.0 => (*x, *y, *b),
        _ => return None,
    };
    Some(FilterFn::DropShadow {
        offset_x,
        offset_y,
        blur,
        // `currentcolor` is black for canvas (no element color applies).
        color: color.unwrap_or([0.0, 0.0, 0.0, 1.0]),
    })
}

fn parse_angle_degrees(value: &str) -> Option<f32> {
    let value = value.trim();
    if value.is_empty() {
        return Some(0.0);
    }
    let (number, scale) = if let Some(v) = value.strip_suffix("deg") {
        (v, 1.0)
    } else if let Some(v) = value.strip_suffix("grad") {
        (v, 0.9)
    } else if let Some(v) = value.strip_suffix("rad") {
        (v, 180.0 / std::f32::consts::PI)
    } else if let Some(v) = value.strip_suffix("turn") {
        (v, 360.0)
    } else if value.parse::<f32>().ok() == Some(0.0) {
        (value, 1.0)
    } else {
        return None;
    };
    number.trim().parse::<f32>().ok().map(|v| v * scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_filter_lists() {
        assert_eq!(parse_filter_list("none", 10.0), Some(vec![]));
        assert_eq!(
            parse_filter_list("blur(2px) brightness(150%)", 10.0),
            Some(vec![FilterFn::Blur(2.0), FilterFn::Brightness(1.5)])
        );
        assert!(parse_filter_list("blur(", 10.0).is_none());
        assert!(parse_filter_list("wobble(1)", 10.0).is_none());
        assert_eq!(
            parse_filter_list("url(#f)", 10.0),
            Some(vec![FilterFn::Url("url(#f)".to_owned())])
        );
    }

    #[test]
    fn parses_drop_shadow_with_nested_color() {
        let parsed = parse_filter_list("drop-shadow(2px 3px 4px rgb(255, 0, 0))", 10.0).unwrap();
        let FilterFn::DropShadow { offset_x, offset_y, blur, color } = parsed[0] else {
            panic!("drop shadow");
        };
        assert_eq!((offset_x, offset_y, blur), (2.0, 3.0, 4.0));
        assert_eq!(color, [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn shadow_offsets_and_tints_alpha() {
        let mut layer = vec![0u8; 3 * 4];
        layer[3] = 255;
        let shadow = Shadow {
            color: [9, 8, 7, 255],
            blur: 0.0,
            offset_x: 1.0,
            offset_y: 0.0,
        };
        let out = shadow_layer(&layer, 3, 1, &shadow);
        assert_eq!(&out[4..8], &[9, 8, 7, 255]);
        assert_eq!(&out[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn box_blur_preserves_total_alpha_inside_the_plane() {
        let mut plane = vec![0.0_f32; 41 * 41];
        plane[20 * 41 + 20] = 255.0;
        gaussian_blur_plane(&mut plane, 41, 41, 3.0);
        let total: f32 = plane.iter().sum();
        assert!((total - 255.0).abs() < 0.5, "{total}");
    }
}
