//! Image sampling for `drawImage` and patterns, on premultiplied texels.
//!
//! Smoothing follows the canvas mapping of `imageSmoothingEnabled` / `imageSmoothingQuality`:
//! off is nearest neighbour, low is bilinear, medium is bilinear on the nearest mipmap level,
//! high is Catmull-Rom bicubic when magnifying and trilinear (two mipmap levels) when minifying.
//! Mipmap levels are built with the 2x2 box (1-2-1 taps on odd sizes) and truncating shifts of the
//! reference rasterizer.

use crate::premul::premultiply_pixel;
use crate::types::DrawImageBlit;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageSmoothing {
    /// `imageSmoothingEnabled = false`: nearest neighbour.
    Off,
    Low,
    Medium,
    High,
}

/// How a texture coordinate outside the image is resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tile {
    /// Repeat the edge texel (`drawImage`, which never samples outside its source rectangle).
    Clamp,
    Repeat,
    /// Transparent outside (`no-repeat` pattern axes).
    Decal,
}

/// Returns the inverse of `[a, b, c, d, e, f]` (x' = a*x + c*y + e, y' = b*x + d*y + f).
pub fn invert_affine(m: [f64; 6]) -> Option<[f64; 6]> {
    let [a, b, c, d, e, f] = m;
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    Some([
        d / det,
        -b / det,
        -c / det,
        a / det,
        (c * f - d * e) / det,
        (b * e - a * f) / det,
    ])
}

/// `m * n` (apply `n` first).
pub fn concat_affine(m: [f64; 6], n: [f64; 6]) -> [f64; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

/// A premultiplied image with lazily built mipmap levels.
#[derive(Clone, Debug)]
pub struct Texture {
    levels: Vec<(Vec<u8>, u32, u32)>,
}

impl Texture {
    /// From straight RGBA8 (decoded images, canvas storage).
    pub fn from_straight(pixels: &[u8], width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 || pixels.len() != width as usize * height as usize * 4 {
            return None;
        }
        let mut premultiplied = pixels.to_vec();
        for pixel in premultiplied.as_chunks_mut::<4>().0 {
            *pixel = premultiply_pixel(*pixel);
        }
        Some(Self {
            levels: vec![(premultiplied, width, height)],
        })
    }

    pub fn width(&self) -> u32 {
        self.levels[0].1
    }

    pub fn height(&self) -> u32 {
        self.levels[0].2
    }

    /// Crops to whole pixels `[x, x + w) x [y, y + h)` of the base level.
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Option<Self> {
        let (pixels, width, height) = &self.levels[0];
        if w == 0 || h == 0 || x + w > *width || y + h > *height {
            return None;
        }
        let mut out = Vec::with_capacity(w as usize * h as usize * 4);
        for row in y..y + h {
            let start = (row as usize * *width as usize + x as usize) * 4;
            out.extend_from_slice(&pixels[start..start + w as usize * 4]);
        }
        Some(Self {
            levels: vec![(out, w, h)],
        })
    }

    fn ensure_levels(&mut self, count: usize) {
        while self.levels.len() < count {
            let (pixels, w, h) = self.levels.last().expect("base level");
            if *w == 1 && *h == 1 {
                break;
            }
            let next = downsample(pixels, *w, *h);
            self.levels.push(next);
        }
    }

    fn texel(level: &(Vec<u8>, u32, u32), x: i64, y: i64, tile_x: Tile, tile_y: Tile) -> [f32; 4] {
        let (pixels, w, h) = level;
        let resolve = |v: i64, n: u32, tile: Tile| -> Option<usize> {
            let n = i64::from(n);
            match tile {
                Tile::Clamp => Some(v.clamp(0, n - 1) as usize),
                Tile::Repeat => Some(v.rem_euclid(n) as usize),
                Tile::Decal => (0..n).contains(&v).then_some(v as usize),
            }
        };
        let (Some(x), Some(y)) = (resolve(x, *w, tile_x), resolve(y, *h, tile_y)) else {
            return [0.0; 4];
        };
        let i = (y * *w as usize + x) * 4;
        [
            f32::from(pixels[i]),
            f32::from(pixels[i + 1]),
            f32::from(pixels[i + 2]),
            f32::from(pixels[i + 3]),
        ]
    }

    /// Premultiplied color (0..255 floats) at base-level texture coordinate `(u, v)`.
    /// `minification` is how many texels one device pixel spans (from the inverse transform).
    pub fn sample(
        &mut self,
        u: f64,
        v: f64,
        tile_x: Tile,
        tile_y: Tile,
        smoothing: ImageSmoothing,
        minification: f64,
    ) -> [f32; 4] {
        match smoothing {
            ImageSmoothing::Off => {
                Self::texel(&self.levels[0], u.floor() as i64, v.floor() as i64, tile_x, tile_y)
            }
            ImageSmoothing::Low => self.bilinear(0, u, v, tile_x, tile_y),
            ImageSmoothing::Medium => {
                let level = mip_level(minification).round().max(0.0) as usize;
                self.ensure_levels(level + 1);
                let level = level.min(self.levels.len() - 1);
                self.bilinear(level, u, v, tile_x, tile_y)
            }
            ImageSmoothing::High => {
                if minification <= 1.0 {
                    return self.bicubic(u, v, tile_x, tile_y);
                }
                let level = mip_level(minification).max(0.0);
                let lower = level.floor() as usize;
                self.ensure_levels(lower + 2);
                let lower = lower.min(self.levels.len() - 1);
                let upper = (lower + 1).min(self.levels.len() - 1);
                let t = (level - lower as f64).clamp(0.0, 1.0) as f32;
                let a = self.bilinear(lower, u, v, tile_x, tile_y);
                if upper == lower {
                    return a;
                }
                let b = self.bilinear(upper, u, v, tile_x, tile_y);
                [0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * t)
            }
        }
    }

    fn bilinear(&self, level: usize, u: f64, v: f64, tile_x: Tile, tile_y: Tile) -> [f32; 4] {
        let base = &self.levels[0];
        let chosen = &self.levels[level];
        let u = u * f64::from(chosen.1) / f64::from(base.1);
        let v = v * f64::from(chosen.2) / f64::from(base.2);
        let (fx, fy) = (u - 0.5, v - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let p00 = Self::texel(chosen, x0, y0, tile_x, tile_y);
        let p10 = Self::texel(chosen, x0 + 1, y0, tile_x, tile_y);
        let p01 = Self::texel(chosen, x0, y0 + 1, tile_x, tile_y);
        let p11 = Self::texel(chosen, x0 + 1, y0 + 1, tile_x, tile_y);
        [0, 1, 2, 3].map(|i| {
            let top = p00[i] + (p10[i] - p00[i]) * tx;
            let bottom = p01[i] + (p11[i] - p01[i]) * tx;
            top + (bottom - top) * ty
        })
    }

    /// Catmull-Rom (B = 0, C = 1/2) bicubic, clamped to a valid premultiplied color.
    fn bicubic(&self, u: f64, v: f64, tile_x: Tile, tile_y: Tile) -> [f32; 4] {
        let level = &self.levels[0];
        let (fx, fy) = (u - 0.5, v - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let wx = catmull_rom_weights(tx);
        let wy = catmull_rom_weights(ty);
        let mut out = [0.0_f32; 4];
        for (j, wy) in wy.iter().enumerate() {
            for (i, wx) in wx.iter().enumerate() {
                let t = Self::texel(level, x0 - 1 + i as i64, y0 - 1 + j as i64, tile_x, tile_y);
                for k in 0..4 {
                    out[k] += t[k] * wx * wy;
                }
            }
        }
        let alpha = out[3].clamp(0.0, 255.0);
        [
            out[0].clamp(0.0, alpha),
            out[1].clamp(0.0, alpha),
            out[2].clamp(0.0, alpha),
            alpha,
        ]
    }
}

fn mip_level(minification: f64) -> f64 {
    if minification <= 1.0 {
        0.0
    } else {
        minification.log2()
    }
}

fn catmull_rom_weights(t: f32) -> [f32; 4] {
    let (t2, t3) = (t * t, t * t * t);
    [
        (-t3 + 2.0 * t2 - t) * 0.5,
        (3.0 * t3 - 5.0 * t2 + 2.0) * 0.5,
        (-3.0 * t3 + 4.0 * t2 + t) * 0.5,
        (t3 - t2) * 0.5,
    ]
}

/// One mipmap step: halves each axis (floor, minimum 1) with 2-tap boxes on even sizes and
/// 1-2-1 taps on odd sizes, summing in integers and truncating.
fn downsample(pixels: &[u8], width: u32, height: u32) -> (Vec<u8>, u32, u32) {
    let (w2, h2) = ((width / 2).max(1), (height / 2).max(1));
    let taps = |n: u32| -> &'static [u32] {
        if n == 1 {
            &[1]
        } else if n % 2 == 0 {
            &[1, 1]
        } else {
            &[1, 2, 1]
        }
    };
    let (tx, ty) = (taps(width), taps(height));
    let shift = (tx.iter().sum::<u32>() * ty.iter().sum::<u32>()).trailing_zeros();
    let mut out = vec![0u8; w2 as usize * h2 as usize * 4];
    for y in 0..h2 {
        for x in 0..w2 {
            let mut sum = [0u32; 4];
            for (j, wy) in ty.iter().enumerate() {
                let sy = (y * 2 + j as u32).min(height - 1);
                for (i, wx) in tx.iter().enumerate() {
                    let sx = (x * 2 + i as u32).min(width - 1);
                    let p = (sy as usize * width as usize + sx as usize) * 4;
                    for k in 0..4 {
                        sum[k] += u32::from(pixels[p + k]) * wx * wy;
                    }
                }
            }
            let o = (y as usize * w2 as usize + x as usize) * 4;
            for k in 0..4 {
                out[o + k] = (sum[k] >> shift) as u8;
            }
        }
    }
    (out, w2, h2)
}

/// Texels per device pixel for an inverse device-to-texture transform (area based).
pub fn minification_of(inverse: [f64; 6]) -> f64 {
    (inverse[0] * inverse[3] - inverse[1] * inverse[2]).abs().sqrt()
}

/// Colors of `drawImage` for every pixel of the device region (premultiplied RGBA8, coverage not
/// applied). `transform` is the current transform; `blit` is already clipped to the bitmap.
#[allow(clippy::too_many_arguments)]
pub fn draw_image_colors(
    texture: &mut Texture,
    blit: DrawImageBlit,
    transform: [f64; 6],
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    smoothing: ImageSmoothing,
) -> Vec<u8> {
    let mut out = vec![0u8; width as usize * height as usize * 4];
    // Device -> user -> source texel.
    let Some(device_to_user) = invert_affine(transform) else {
        return out;
    };
    let sx = blit.source_width / blit.dest_width;
    let sy = blit.source_height / blit.dest_height;
    let user_to_source = [
        sx,
        0.0,
        0.0,
        sy,
        blit.source_x - blit.dest_x * sx,
        blit.source_y - blit.dest_y * sy,
    ];
    let m = concat_affine(user_to_source, device_to_user);
    let minification = minification_of(m);
    // drawImage samples only inside its source rectangle: clamp into it.
    let (left, top) = (blit.source_x, blit.source_y);
    let (right, bottom) = (
        blit.source_x + blit.source_width,
        blit.source_y + blit.source_height,
    );
    for y in 0..height as usize {
        for x in 0..width as usize {
            let px = f64::from(origin_x) + x as f64 + 0.5;
            let py = f64::from(origin_y) + y as f64 + 0.5;
            let u = (m[0] * px + m[2] * py + m[4]).clamp(left, right);
            let v = (m[1] * px + m[3] * py + m[5]).clamp(top, bottom);
            let color = texture.sample(u, v, Tile::Clamp, Tile::Clamp, smoothing, minification);
            let i = (y * width as usize + x) * 4;
            for k in 0..4 {
                out[i + k] = (color[k].clamp(0.0, 255.0) + 0.5) as u8;
            }
        }
    }
    out
}

/// Non-antialiased coverage for `drawImage` when the transform keeps rectangles axis aligned
/// and the destination spans at least one device pixel on both axes; the reference engine
/// draws such images without antialiasing. Edges round like the non-antialiased rectangle
/// fill: pixel columns `floor(x0 + 0.5) .. floor(x1 + 0.5)`, the same for rows.
/// Returns `None` when antialiased coverage must be rasterized instead.
pub fn pixel_aligned_image_coverage(
    transform: [f64; 6],
    dest: [f64; 4],
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let [a, b, c, d, e, f] = transform;
    if b != 0.0 || c != 0.0 {
        return None;
    }
    let x0 = a * dest[0] + e;
    let x1 = a * (dest[0] + dest[2]) + e;
    let y0 = d * dest[1] + f;
    let y1 = d * (dest[1] + dest[3]) + f;
    let (x0, x1) = (x0.min(x1), x0.max(x1));
    let (y0, y1) = (y0.min(y1), y0.max(y1));
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
        return None;
    }
    let round = |v: f64| (v + 0.5).floor() as i64;
    let (left, right, top, bottom) = (round(x0), round(x1), round(y0), round(y1));
    let mut out = vec![0u8; width as usize * height as usize];
    for y in 0..height as usize {
        let row = i64::from(origin_y) + y as i64;
        if row < top || row >= bottom {
            continue;
        }
        for x in 0..width as usize {
            let column = i64::from(origin_x) + x as i64;
            if column >= left && column < right {
                out[y * width as usize + x] = 255;
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_draw_copies_pixels_exactly() {
        let source = vec![255, 0, 0, 255, 0, 255, 0, 255];
        let mut texture = Texture::from_straight(&source, 2, 1).unwrap();
        let blit = DrawImageBlit::new(0.0, 0.0, 2.0, 1.0, 1.0, 0.0, 2.0, 1.0).unwrap();
        let colors = draw_image_colors(
            &mut texture,
            blit,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            1,
            0,
            2,
            1,
            ImageSmoothing::Off,
        );
        assert_eq!(colors, source);
        let coverage = pixel_aligned_image_coverage(
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            [1.0, 0.0, 2.0, 1.0],
            0,
            0,
            4,
            1,
        )
        .unwrap();
        assert_eq!(coverage, [0, 255, 255, 0]);
    }

    #[test]
    fn invert_affine_round_trips() {
        let m = [2.0, 0.0, 0.0, 3.0, 5.0, 7.0];
        let inv = invert_affine(m).unwrap();
        let id = concat_affine(m, inv);
        for (got, want) in id.iter().zip([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]) {
            assert!((got - want).abs() < 1e-12);
        }
        assert!(invert_affine([0.0; 6]).is_none());
    }

    #[test]
    fn mipmap_halves_with_truncation() {
        let pixels = vec![1, 0, 0, 255, 2, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
        let (level, w, h) = downsample(&pixels, 2, 2);
        assert_eq!((w, h), (1, 1));
        assert_eq!(level, vec![0, 0, 0, 255]);
    }
}
