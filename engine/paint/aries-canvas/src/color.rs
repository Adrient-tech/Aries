//! CSS color parsing for canvas styles, gradient stops, shadows and filters.

use style::color::ColorSpace;

/// Parses any CSS color (named, hex, rgb(), hsl(), lab(), color(), ...) into straight sRGB
/// components in `0..=1`. `currentcolor` and system colors resolve as the CSS parser does.
pub fn parse_css_color_rgba(value: &str) -> Option<[f32; 4]> {
    let color = aries_css_parse::parse_absolute_css_color(value.trim())?;
    let srgb = color.to_color_space(ColorSpace::Srgb);
    Some(srgb.raw_components().map(|component| component.clamp(0.0, 1.0)))
}

/// Straight float color to the 8-bit form canvas serialization and shadows use.
pub fn color_to_rgba8(color: [f32; 4]) -> [u8; 4] {
    color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn srgb_decode(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn srgb_encode(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// sRGB to Display P3 (same transfer curve, wider primaries, D65 white).
pub fn srgb_to_display_p3([r, g, b]: [f32; 3]) -> [f32; 3] {
    let (r, g, b) = (srgb_decode(r), srgb_decode(g), srgb_decode(b));
    let linear = [
        0.822_462_1 * r + 0.177_538 * g,
        0.033_194_1 * r + 0.966_805_8 * g,
        0.017_082_7 * r + 0.072_397_4 * g + 0.910_519_9 * b,
    ];
    linear.map(|v| srgb_encode(v.clamp(0.0, 1.0)))
}

/// A straight color for a canvas whose color space is Display P3.
pub fn color_to_display_p3([r, g, b, a]: [f32; 4]) -> [f32; 4] {
    let [r, g, b] = srgb_to_display_p3([r, g, b]);
    [r, g, b, a]
}

/// Converts straight sRGB RGBA8 pixels to Display P3 in place (sRGB images drawn into a
/// `colorSpace: "display-p3"` canvas).
pub fn convert_rgba8_srgb_to_display_p3(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let rgb = [pixel[0], pixel[1], pixel[2]].map(|v| f32::from(v) / 255.0);
        let p3 = srgb_to_display_p3(rgb);
        for (channel, value) in pixel.iter_mut().zip(p3) {
            *channel = (value * 255.0 + 0.5) as u8;
        }
    }
}
