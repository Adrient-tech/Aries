//! Premultiplied 8-bit arithmetic with the exact rounding of the reference 2D rasterizer.
//!
//! The canvas bitmap is defined in premultiplied RGBA8. The storage itself keeps the straight
//! form `unpremultiply(P)`, which is lossless: for every premultiplied pixel `P` with alpha
//! `A > 0`, `premultiply(unpremultiply(P)) == P`, because unpremultiplying spreads values apart by
//! `255 / A >= 1` and the rounding error of the way back is at most `A / 510 < 0.5`. So every
//! straight pixel this crate stores maps to exactly one premultiplied pixel, and reading the
//! bitmap back (`getImageData`) yields the same bytes a premultiplied store would.

/// The low-precision pipeline's divide by 255.
///
/// On x86 the reference uses the fast approximation `(v + 255) >> 8`; on ARM it computes the
/// exactly rounded `(v + 127) / 255` with two rounding shifts. Both are reproduced here.
#[inline]
pub fn div255(v: u16) -> u16 {
    #[cfg(target_arch = "aarch64")]
    {
        let v = u32::from(v);
        (((v + ((v + 128) >> 8)) + 128) >> 8) as u16
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        ((u32::from(v) + 255) >> 8) as u16
    }
}

/// `round(a * b / 255)`, computed the way the pixel converters do (`MulDiv255Round`).
#[inline]
pub fn mul_div255_round(a: u8, b: u8) -> u8 {
    let product = u32::from(a) * u32::from(b) + 128;
    ((product + (product >> 8)) >> 8) as u8
}

/// Straight to premultiplied, as `putImageData` and image decoding do.
#[inline]
pub fn premultiply_pixel([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    if a == 255 {
        return [r, g, b, a];
    }
    [
        mul_div255_round(r, a),
        mul_div255_round(g, a),
        mul_div255_round(b, a),
        a,
    ]
}

/// Premultiplied to straight, as `getImageData` does: the high-precision pipeline loads bytes as
/// `v / 255`, multiplies colors by `1 / a`, clamps and stores `v * 255` rounded to nearest even.
#[inline]
pub fn unpremultiply_pixel([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    if a == 255 {
        return [r, g, b, a];
    }
    if a == 0 {
        return [0; 4];
    }
    let to_float = |v: u8| f32::from(v) * (1.0 / 255.0);
    let scale = 1.0 / to_float(a);
    let store = |v: u8| ((to_float(v) * scale).clamp(0.0, 1.0) * 255.0).round_ties_even() as u8;
    [store(r), store(g), store(b), a]
}

pub fn premultiply_buffer(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        *pixel = premultiply_pixel(*pixel);
    }
}

pub fn unpremultiply_buffer(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        *pixel = unpremultiply_pixel(*pixel);
    }
}

/// Rounds straight pixels through the premultiplied bitmap representation.
pub fn quantize_premultiplied_in_place(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        *pixel = unpremultiply_pixel(premultiply_pixel(*pixel));
    }
}

/// Float to byte with the low-precision pipeline's conversion: `(v * 255 + 0.5)` truncated.
#[inline]
pub fn unit_to_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Premultiplied solid paint color: the paint's float color, alpha multiplied by
/// `globalAlpha`, premultiplied in float and converted per channel.
pub fn solid_paint_color(straight: [f32; 4], global_alpha: f32) -> [u8; 4] {
    let alpha = (straight[3] * global_alpha).clamp(0.0, 1.0);
    [
        unit_to_byte(straight[0] * alpha),
        unit_to_byte(straight[1] * alpha),
        unit_to_byte(straight[2] * alpha),
        unit_to_byte(alpha),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiply_round_trip_is_lossless_for_premultiplied_values() {
        for a in 1..=255u8 {
            for p in 0..=a {
                let straight = unpremultiply_pixel([p, 0, 0, a]);
                assert_eq!(premultiply_pixel(straight)[0], p, "a={a} p={p}");
            }
        }
    }

    #[test]
    fn put_get_round_trip_matches_premultiplied_storage() {
        let mut pixels = [255, 128, 3, 128, 9, 9, 9, 0, 1, 2, 3, 255];
        quantize_premultiplied_in_place(&mut pixels);
        assert_eq!(&pixels[4..8], &[0, 0, 0, 0]);
        assert_eq!(&pixels[8..12], &[1, 2, 3, 255]);
        assert_eq!(pixels[3], 128);
        // 255 * 128 / 255 = 128 premultiplied, back to 255.
        assert_eq!(pixels[0], 255);
    }

    #[test]
    fn mul_div255_round_is_exact_rounding() {
        for a in 0..=255u8 {
            for b in 0..=255u8 {
                let exact = ((u32::from(a) * u32::from(b)) as f64 / 255.0).round() as u8;
                assert_eq!(mul_div255_round(a, b), exact);
            }
        }
    }
}
