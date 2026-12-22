//! Per-pixel projective (perspective-correct) image warp for CSS 3D planes.
//!
//! The paint backend only draws images through affine maps. A perspective
//! plane is therefore resampled here: for every destination pixel the inverse
//! homography gives the exact source position (a divide by `w` per pixel), the
//! source is filtered for the local footprint of that pixel (trilinear over a
//! mip pyramid with up to [`MAX_ANISO`] taps along the stretched axis) and the
//! plane's four straight edges are anti-aliased analytically. The result is
//! premultiplied RGBA that the caller draws at an integer offset, so the
//! backend does not resample it again.
//!
//! Everything in this module is pure data in, pure data out.

use std::sync::Arc;

use peniko::kurbo::{Point, Rect};
use rayon::prelude::*;

/// Points whose homogeneous `w` is not larger than this are at or behind the
/// viewer and are never drawn.
pub(super) const MIN_W: f64 = 1e-6;
/// Most samples taken along the stretched axis of a pixel footprint.
const MAX_ANISO: usize = 8;
/// Grid resolution of the footprint probe, per axis.
const PROBE_GRID: usize = 17;

/// Row-major 3x3 matrix acting on `[x, y, 1]` column vectors.
pub(super) type Mat3 = [f64; 9];

pub(super) fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [0.0; 9];
    for row in 0..3 {
        for column in 0..3 {
            out[row * 3 + column] = (0..3).map(|k| a[row * 3 + k] * b[k * 3 + column]).sum();
        }
    }
    out
}

/// Inverse by cofactors; `None` for a singular or non-finite matrix.
pub(super) fn mat3_inverse(m: &Mat3) -> Option<Mat3> {
    let det = m[0] * (m[4] * m[8] - m[5] * m[7]) - m[1] * (m[3] * m[8] - m[5] * m[6])
        + m[2] * (m[3] * m[7] - m[4] * m[6]);
    if !det.is_finite() || det.abs() < 1e-300 {
        return None;
    }
    let inv = 1.0 / det;
    let out = [
        (m[4] * m[8] - m[5] * m[7]) * inv,
        (m[2] * m[7] - m[1] * m[8]) * inv,
        (m[1] * m[5] - m[2] * m[4]) * inv,
        (m[5] * m[6] - m[3] * m[8]) * inv,
        (m[0] * m[8] - m[2] * m[6]) * inv,
        (m[2] * m[3] - m[0] * m[5]) * inv,
        (m[3] * m[7] - m[4] * m[6]) * inv,
        (m[1] * m[6] - m[0] * m[7]) * inv,
        (m[0] * m[4] - m[1] * m[3]) * inv,
    ];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// Homogeneous `w` of `m` at `(x, y)`.
pub(super) fn w_at(m: &Mat3, x: f64, y: f64) -> f64 {
    m[6] * x + m[7] * y + m[8]
}

/// Forward projection; `None` at or behind the viewer.
pub(super) fn project(m: &Mat3, p: Point) -> Option<Point> {
    let w = w_at(m, p.x, p.y);
    (w > MIN_W).then(|| {
        Point::new(
            (m[0] * p.x + m[1] * p.y + m[2]) / w,
            (m[3] * p.x + m[4] * p.y + m[5]) / w,
        )
    })
}

/// Sutherland-Hodgman clip keeping the part of a convex polygon where
/// `inside(p) >= 0`. `inside` must be linear in the point.
pub(super) fn clip_polygon(polygon: &[Point], inside: impl Fn(Point) -> f64) -> Vec<Point> {
    let mut out = Vec::with_capacity(polygon.len() + 1);
    for (index, &current) in polygon.iter().enumerate() {
        let next = polygon[(index + 1) % polygon.len()];
        let (sc, sn) = (inside(current), inside(next));
        if sc >= 0.0 {
            out.push(current);
        }
        if (sc >= 0.0) != (sn >= 0.0) {
            out.push(current + (next - current) * (sc / (sc - sn)));
        }
    }
    out
}

fn rect_polygon(rect: Rect) -> Vec<Point> {
    vec![
        Point::new(rect.x0, rect.y0),
        Point::new(rect.x1, rect.y0),
        Point::new(rect.x1, rect.y1),
        Point::new(rect.x0, rect.y1),
    ]
}

fn bounding_rect(points: &[Point]) -> Option<Rect> {
    let first = points.first()?;
    let mut rect = Rect::from_points(*first, *first);
    for point in &points[1..] {
        rect = rect.union_pt(*point);
    }
    Some(rect)
}

/// Integer pixel rectangle of the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DestRect {
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
}

impl DestRect {
    pub fn as_rect(self) -> Rect {
        Rect::new(
            self.x as f64,
            self.y as f64,
            self.x as f64 + f64::from(self.width),
            self.y as f64 + f64::from(self.height),
        )
    }

    pub fn byte_len(self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4)
    }
}

/// Destination pixels that can receive part of `source` after the exact
/// projection `h`: the source rectangle is cut at the viewer plane, projected,
/// and limited to `visible`.
pub(super) fn visible_dest_bounds(h: &Mat3, source: Rect, visible: Rect) -> Option<DestRect> {
    let polygon = clip_polygon(&rect_polygon(source), |p| w_at(h, p.x, p.y) - 2.0 * MIN_W);
    let projected: Vec<Point> = polygon.iter().filter_map(|&p| project(h, p)).collect();
    let bounds = bounding_rect(&projected)?.intersect(visible);
    if !(bounds.width() > 0.0 && bounds.height() > 0.0) {
        return None;
    }
    let (x0, y0) = (bounds.x0.floor(), bounds.y0.floor());
    let (x1, y1) = (bounds.x1.ceil(), bounds.y1.ceil());
    Some(DestRect {
        x: x0 as i64,
        y: y0 as i64,
        width: (x1 - x0) as u32,
        height: (y1 - y0) as u32,
    })
}

/// The part of `source` (a bounding box) that can land inside `dest`, grown
/// by `margin` source pixels for filtering. `None` when nothing lands there.
/// Exact: every side of `dest` is a half-plane in source space because the
/// projection preserves straight lines.
pub(super) fn source_needed(h: &Mat3, source: Rect, dest: Rect, margin: f64) -> Option<Rect> {
    let mut polygon = clip_polygon(&rect_polygon(source), |p| w_at(h, p.x, p.y) - 2.0 * MIN_W);
    // For w > 0: x' >= X0  <=>  (row0 - X0 * row2) . (s, 1) >= 0, and so on.
    let row = |i: usize, p: Point| h[i * 3] * p.x + h[i * 3 + 1] * p.y + h[i * 3 + 2];
    let sides: [(usize, f64, f64); 4] = [
        (0, dest.x0, 1.0),
        (0, dest.x1, -1.0),
        (1, dest.y0, 1.0),
        (1, dest.y1, -1.0),
    ];
    for (axis, bound, sign) in sides {
        if polygon.len() < 3 {
            return None;
        }
        polygon = clip_polygon(&polygon, |p| sign * (row(axis, p) - bound * row(2, p)));
    }
    let bounds = bounding_rect(&polygon)?;
    let grown = Rect::new(
        bounds.x0 - margin,
        bounds.y0 - margin,
        bounds.x1 + margin,
        bounds.y1 + margin,
    )
    .intersect(source);
    (grown.width() > 0.0 && grown.height() > 0.0).then_some(grown)
}

/// Where one destination pixel centre lands in the source, with the local
/// derivatives of that position.
#[derive(Clone, Copy, Debug)]
pub(super) struct SourceSample {
    pub x: f64,
    pub y: f64,
    /// Change of the source position for one destination pixel to the right.
    pub dx: (f64, f64),
    /// Change of the source position for one destination pixel down.
    pub dy: (f64, f64),
}

/// Inverse-maps destination point `(px, py)`. `m` is the forward map and
/// `inv` its inverse. `None` when the source point is at or behind the viewer.
pub(super) fn sample_at(m: &Mat3, inv: &Mat3, px: f64, py: f64) -> Option<SourceSample> {
    let c = inv[6] * px + inv[7] * py + inv[8];
    if !(c.is_finite() && c != 0.0) {
        return None;
    }
    let x = (inv[0] * px + inv[1] * py + inv[2]) / c;
    let y = (inv[3] * px + inv[4] * py + inv[5]) / c;
    if !(x.is_finite() && y.is_finite()) || w_at(m, x, y) <= MIN_W {
        return None;
    }
    // d/dpx of (n / c) is (n_x - x * c_x) / c, and likewise for y.
    Some(SourceSample {
        x,
        y,
        dx: ((inv[0] - x * inv[6]) / c, (inv[3] - y * inv[6]) / c),
        dy: ((inv[1] - x * inv[7]) / c, (inv[4] - y * inv[7]) / c),
    })
}

/// Summary of how a plane is scaled over the visible destination.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Footprints {
    /// Longest footprint axis, in source pixels per destination pixel.
    pub max_axis: f64,
    /// 10th percentile of the footprint's side (square root of its area).
    /// Below 1 the plane is magnified over most of its extent.
    pub areal_low: f64,
}

/// Samples the footprint on a grid over `dest`. `None` when no grid point
/// lands on the source.
pub(super) fn probe_footprints(h: &Mat3, source: Rect, dest: DestRect) -> Option<Footprints> {
    let inv = mat3_inverse(h)?;
    let grown = source.inflate(1.0, 1.0);
    let mut sides = Vec::new();
    let mut max_axis: f64 = 0.0;
    for j in 0..PROBE_GRID {
        for i in 0..PROBE_GRID {
            let px = dest.x as f64 + (i as f64 + 0.5) / PROBE_GRID as f64 * f64::from(dest.width);
            let py = dest.y as f64 + (j as f64 + 0.5) / PROBE_GRID as f64 * f64::from(dest.height);
            let Some(s) = sample_at(h, &inv, px, py) else {
                continue;
            };
            if !grown.contains(Point::new(s.x, s.y)) {
                continue;
            }
            let area = (s.dx.0 * s.dy.1 - s.dx.1 * s.dy.0).abs();
            if area > 0.0 && area.is_finite() {
                sides.push(area.sqrt());
            }
            max_axis = max_axis.max(s.dx.0.hypot(s.dx.1)).max(s.dy.0.hypot(s.dy.1));
        }
    }
    if sides.is_empty() {
        return None;
    }
    sides.sort_by(|a, b| a.total_cmp(b));
    Some(Footprints {
        max_axis,
        areal_low: sides[sides.len() / 10],
    })
}

/// Integer oversampling for rendering the source so a magnified plane stays
/// sharp: enough to bring the low-percentile footprint to about one source
/// pixel per destination pixel, within `1..=max`.
pub(super) fn supersample_factor(footprints: Footprints, max: u32) -> u32 {
    if !(footprints.areal_low > 0.0) {
        return 1;
    }
    ((1.0 / footprints.areal_low - 1e-6).ceil().max(1.0) as u32).min(max.max(1))
}

// ---- texture -------------------------------------------------------------

struct Level {
    width: usize,
    height: usize,
    /// Premultiplied RGBA8.
    data: Vec<u8>,
}

/// A straight-alpha RGBA8 image plus, when needed, a premultiplied mip
/// pyramid for minified sampling.
pub(super) struct Texture {
    base: Arc<Vec<u8>>,
    width: usize,
    height: usize,
    levels: Vec<Level>,
}

impl Texture {
    /// `base` holds `width * height` straight-alpha RGBA8 pixels. The pyramid
    /// is built only when `mips` is set.
    pub fn new(base: Arc<Vec<u8>>, width: usize, height: usize, mips: bool) -> Self {
        debug_assert_eq!(base.len(), width * height * 4);
        let mut texture = Self {
            base,
            width,
            height,
            levels: Vec::new(),
        };
        if mips {
            texture.build_pyramid();
        }
        texture
    }

    /// Bytes held by the pyramid (the base image is shared with the caller).
    pub fn pyramid_bytes_estimate(width: usize, height: usize) -> usize {
        width * height * 4 / 3 + 64
    }

    fn level_size(&self, level: usize) -> (usize, usize) {
        if level == 0 {
            (self.width, self.height)
        } else {
            let l = &self.levels[level - 1];
            (l.width, l.height)
        }
    }

    /// Number of levels including the base.
    pub fn level_count(&self) -> usize {
        self.levels.len() + 1
    }

    fn build_pyramid(&mut self) {
        let (mut w, mut h) = (self.width, self.height);
        while w > 1 || h > 1 {
            let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
            let previous = self.levels.len();
            let mut data = vec![0u8; nw * nh * 4];
            data.par_chunks_mut(nw * 4).enumerate().for_each(|(y, row)| {
                for x in 0..nw {
                    let mut sum = [0.0f32; 4];
                    for (ox, oy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                        let t = self.fetch(
                            previous,
                            (x * 2 + ox).min(w - 1) as i64,
                            (y * 2 + oy).min(h - 1) as i64,
                        );
                        for c in 0..4 {
                            sum[c] += t[c];
                        }
                    }
                    for c in 0..4 {
                        row[x * 4 + c] = quantize(sum[c] * 0.25);
                    }
                }
            });
            self.levels.push(Level {
                width: nw,
                height: nh,
                data,
            });
            w = nw;
            h = nh;
        }
    }

    /// Premultiplied texel in `0..=1`, with coordinates clamped to the edge.
    fn fetch(&self, level: usize, x: i64, y: i64) -> [f32; 4] {
        let (w, h) = self.level_size(level);
        let x = x.clamp(0, w as i64 - 1) as usize;
        let y = y.clamp(0, h as i64 - 1) as usize;
        let at = (y * w + x) * 4;
        if level == 0 {
            let p = &self.base[at..at + 4];
            let a = f32::from(p[3]) / 255.0;
            [
                f32::from(p[0]) / 255.0 * a,
                f32::from(p[1]) / 255.0 * a,
                f32::from(p[2]) / 255.0 * a,
                a,
            ]
        } else {
            let p = &self.levels[level - 1].data[at..at + 4];
            [
                f32::from(p[0]) / 255.0,
                f32::from(p[1]) / 255.0,
                f32::from(p[2]) / 255.0,
                f32::from(p[3]) / 255.0,
            ]
        }
    }

    /// Bilinear sample; `(x, y)` are in base-image pixels, centres at +0.5.
    fn bilinear(&self, level: usize, x: f64, y: f64) -> [f32; 4] {
        let (w, h) = self.level_size(level);
        let fx = x * w as f64 / self.width as f64 - 0.5;
        let fy = y * h as f64 / self.height as f64 - 0.5;
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let a = self.fetch(level, x0, y0);
        let b = self.fetch(level, x0 + 1, y0);
        let c = self.fetch(level, x0, y0 + 1);
        let d = self.fetch(level, x0 + 1, y0 + 1);
        let mut out = [0.0; 4];
        for i in 0..4 {
            let top = a[i] + (b[i] - a[i]) * tx;
            let bottom = c[i] + (d[i] - c[i]) * tx;
            out[i] = top + (bottom - top) * ty;
        }
        out
    }

    /// Trilinear sample at fractional level `lod` (clamped to the pyramid).
    fn trilinear(&self, x: f64, y: f64, lod: f64) -> [f32; 4] {
        let top = (self.level_count() - 1) as f64;
        let lod = lod.clamp(0.0, top);
        let low = lod.floor();
        let t = (lod - low) as f32;
        let a = self.bilinear(low as usize, x, y);
        if t <= 0.0 || low >= top {
            return a;
        }
        let b = self.bilinear(low as usize + 1, x, y);
        [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ]
    }
}

fn quantize(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

// ---- warp ----------------------------------------------------------------

/// Everything one warp needs, in the texture's pixel space.
pub(super) struct Warp<'a> {
    pub texture: &'a Texture,
    /// Texture pixels -> destination device pixels.
    pub forward: Mat3,
    pub inverse: Mat3,
    /// True content rectangle in texture pixels (may extend past the texture
    /// when the texture was cropped); its four edges are anti-aliased.
    pub content: Rect,
}

impl<'a> Warp<'a> {
    pub fn new(texture: &'a Texture, forward: Mat3, content: Rect) -> Option<Self> {
        Some(Self {
            texture,
            inverse: mat3_inverse(&forward)?,
            forward,
            content,
        })
    }

    /// Premultiplied colour of the destination pixel whose centre is
    /// `(px, py)`, or `None` when it is not covered.
    pub fn shade(&self, px: f64, py: f64) -> Option<[f32; 4]> {
        let s = sample_at(&self.forward, &self.inverse, px, py)?;
        let coverage = self.coverage(&s)?;
        let (lx, ly) = (s.dx.0.hypot(s.dx.1), s.dy.0.hypot(s.dy.1));
        let (major, minor, axis) = if lx >= ly {
            (lx, ly, s.dx)
        } else {
            (ly, lx, s.dy)
        };
        let (taps, lod) = if major <= 1.0 || !major.is_finite() {
            (1, 0.0)
        } else {
            let taps = ((major / minor.max(1.0)).ceil() as usize).clamp(1, MAX_ANISO);
            (taps, (major / taps as f64).max(1.0).log2())
        };
        let mut sum = [0.0f32; 4];
        for tap in 0..taps {
            let t = (tap as f64 + 0.5) / taps as f64 - 0.5;
            let c = self
                .texture
                .trilinear(s.x + axis.0 * t, s.y + axis.1 * t, lod);
            for i in 0..4 {
                sum[i] += c[i];
            }
        }
        let scale = coverage as f32 / taps as f32;
        Some(sum.map(|v| v * scale))
    }

    /// Anti-aliasing coverage of the four content edges. Each edge is a
    /// straight line on screen, so the signed distance in destination pixels
    /// is the edge function divided by its screen-space gradient; the pixel
    /// is covered by `clamp(distance + 0.5)`, combined over the edges.
    fn coverage(&self, s: &SourceSample) -> Option<f64> {
        let r = self.content;
        // (value of the edge function, its derivative per destination pixel)
        let edges = [
            (s.x - r.x0, s.dx.0, s.dy.0),
            (r.x1 - s.x, -s.dx.0, -s.dy.0),
            (s.y - r.y0, s.dx.1, s.dy.1),
            (r.y1 - s.y, -s.dx.1, -s.dy.1),
        ];
        let mut coverage = 1.0;
        for (value, gx, gy) in edges {
            let length = gx.hypot(gy);
            let distance = if length > 1e-12 {
                value / length
            } else if value >= 0.0 {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            };
            let c = (distance + 0.5).clamp(0.0, 1.0);
            if c <= 0.0 {
                return None;
            }
            coverage *= c;
        }
        Some(coverage)
    }

    /// Renders `dest` into premultiplied RGBA8, rows in parallel.
    pub fn render(&self, dest: DestRect) -> Vec<u8> {
        let row_bytes = dest.width as usize * 4;
        let mut out = vec![0u8; dest.byte_len()];
        if row_bytes == 0 {
            return out;
        }
        out.par_chunks_mut(row_bytes).enumerate().for_each(|(row, line)| {
            let py = (dest.y + row as i64) as f64 + 0.5;
            for column in 0..dest.width as usize {
                let px = (dest.x + column as i64) as f64 + 0.5;
                if let Some(color) = self.shade(px, py) {
                    for c in 0..4 {
                        line[column * 4 + c] = quantize(color[c]);
                    }
                }
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(width: usize, height: usize, period: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                let on = ((x / period) + (y / period)) % 2 == 0;
                let v = if on { 255 } else { 0 };
                data.extend_from_slice(&[v, v, v, 255]);
            }
        }
        data
    }

    fn identity() -> Mat3 {
        [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]
    }

    fn approx(a: f64, b: f64, eps: f64) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn inverse_round_trips() {
        let h = [1.2, 0.1, 5.0, -0.2, 0.9, 7.0, 0.002, 0.001, 1.0];
        let inv = mat3_inverse(&h).unwrap();
        let product = mat3_mul(&h, &inv);
        for (i, v) in product.iter().enumerate() {
            let expected = if i % 4 == 0 { 1.0 } else { 0.0 };
            assert!(approx(*v, expected, 1e-9), "{product:?}");
        }
        assert!(mat3_inverse(&[0.0; 9]).is_none());
    }

    #[test]
    fn projection_divides_by_w_and_rejects_behind_viewer() {
        let h = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.01, 0.0, 1.0];
        let p = project(&h, Point::new(100.0, 50.0)).unwrap();
        assert!(approx(p.x, 50.0, 1e-9) && approx(p.y, 25.0, 1e-9));
        // w = 1 + 0.01 * x is negative for x < -100.
        assert!(project(&h, Point::new(-150.0, 0.0)).is_none());
        assert!(project(&h, Point::new(-100.0, 0.0)).is_none());
    }

    #[test]
    fn identity_warp_reproduces_pixels_exactly() {
        let base = Arc::new(checker(8, 8, 1));
        let texture = Texture::new(base.clone(), 8, 8, false);
        let warp = Warp::new(&texture, identity(), Rect::new(0.0, 0.0, 8.0, 8.0)).unwrap();
        let dest = DestRect { x: 0, y: 0, width: 8, height: 8 };
        let out = warp.render(dest);
        assert_eq!(out, *base);
    }

    #[test]
    fn content_edge_is_half_covered_when_it_crosses_a_pixel_centre() {
        let texture = Texture::new(Arc::new(checker(8, 8, 8)), 8, 8, false);
        // The right edge sits at x = 3.5, through the centre of pixel 3.
        let warp = Warp::new(&texture, identity(), Rect::new(0.0, 0.0, 3.5, 8.0)).unwrap();
        let inside = warp.shade(2.5, 4.5).unwrap();
        let edge = warp.shade(3.5, 4.5).unwrap();
        assert!(approx(f64::from(inside[3]), 1.0, 1e-6));
        assert!(approx(f64::from(edge[3]), 0.5, 1e-6));
        assert!(warp.shade(5.5, 4.5).is_none());
    }

    #[test]
    fn perspective_pixels_sample_the_exact_source_position() {
        // A vertical-axis tilt: x' = x / (1 + 0.004 x).
        let h = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.004, 0.0, 1.0];
        let inv = mat3_inverse(&h).unwrap();
        for source_x in [10.0, 80.0, 190.0] {
            let projected = project(&h, Point::new(source_x, 30.0)).unwrap();
            let s = sample_at(&h, &inv, projected.x, projected.y).unwrap();
            assert!(approx(s.x, source_x, 1e-7) && approx(s.y, 30.0, 1e-7));
        }
        // The far side is more minified than the near side.
        let near = sample_at(&h, &inv, 5.0, 30.0).unwrap();
        let far = sample_at(&h, &inv, 100.0, 30.0).unwrap();
        assert!(far.dx.0 > near.dx.0);
    }

    #[test]
    fn pixels_behind_the_viewer_are_not_drawn() {
        let h = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.01, 0.0, 1.0];
        let texture = Texture::new(Arc::new(checker(16, 16, 4)), 16, 16, false);
        let warp = Warp::new(&texture, h, Rect::new(-200.0, 0.0, 16.0, 16.0)).unwrap();
        // Destination x = 200 inverse-maps to source x = -200, where w = -1.
        assert!(warp.shade(200.0, 8.0).is_none());
        // Destination x = -300 maps to source x = -75, in front of the viewer.
        assert!(warp.shade(-300.0, 8.0).is_some());
    }

    #[test]
    fn source_rectangle_is_cut_at_the_viewer_plane() {
        let h = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.01, 0.0, 1.0];
        let source = Rect::new(-400.0, 0.0, 400.0, 100.0);
        let visible = Rect::new(-1000.0, -1000.0, 1000.0, 1000.0);
        let dest = visible_dest_bounds(&h, source, visible).unwrap();
        // The cut keeps only x > -100; the right edge x = 400 lands at 80.
        let r = dest.as_rect();
        assert!(r.x0 >= -1000.0 && r.x1 >= 80.0 && r.x1 <= 81.0, "{r:?}");
        // Fully behind the viewer: nothing to draw.
        assert!(visible_dest_bounds(&h, Rect::new(-400.0, 0.0, -150.0, 10.0), visible).is_none());
    }

    #[test]
    fn source_needed_matches_the_visible_window() {
        let h = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.002, 0.0, 1.0];
        let source = Rect::new(0.0, 0.0, 1000.0, 200.0);
        // Destination x in [0, 100]: source x = x' / (1 - 0.002 x').
        let needed = source_needed(&h, source, Rect::new(0.0, 0.0, 100.0, 200.0), 0.0).unwrap();
        assert!(approx(needed.x0, 0.0, 1e-6));
        assert!(approx(needed.x1, 100.0 / (1.0 - 0.2), 1e-6));
        // A window that no source point reaches.
        assert!(source_needed(&h, source, Rect::new(5000.0, 0.0, 6000.0, 10.0), 0.0).is_none());
    }

    #[test]
    fn pyramid_halves_down_to_one_pixel() {
        let texture = Texture::new(Arc::new(checker(37, 21, 1)), 37, 21, true);
        assert_eq!(texture.level_size(texture.level_count() - 1), (1, 1));
        assert_eq!(texture.level_size(1), (19, 11));
    }

    #[test]
    fn minified_checker_filters_to_grey() {
        // 64x64 one-pixel checker drawn at 1/8 size: every destination pixel
        // covers an 8x8 source block, which averages to mid grey.
        let texture = Texture::new(Arc::new(checker(64, 64, 1)), 64, 64, true);
        let forward = [0.125, 0.0, 0.0, 0.0, 0.125, 0.0, 0.0, 0.0, 1.0];
        let warp = Warp::new(&texture, forward, Rect::new(0.0, 0.0, 64.0, 64.0)).unwrap();
        let out = warp.shade(4.5, 4.5).unwrap();
        assert!(approx(f64::from(out[0]), 0.5, 0.06), "{out:?}");
        assert!(approx(f64::from(out[3]), 1.0, 1e-6));
    }

    #[test]
    fn stretched_axis_takes_several_taps() {
        // Squashed vertically 16:1: a horizontal stripe pattern averages out.
        let mut data = Vec::new();
        for y in 0..64 {
            for _ in 0..64 {
                let v = if y % 2 == 0 { 255 } else { 0 };
                data.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let texture = Texture::new(Arc::new(data), 64, 64, true);
        let forward = [1.0, 0.0, 0.0, 0.0, 1.0 / 16.0, 0.0, 0.0, 0.0, 1.0];
        let warp = Warp::new(&texture, forward, Rect::new(0.0, 0.0, 64.0, 64.0)).unwrap();
        let out = warp.shade(32.5, 2.5).unwrap();
        assert!(approx(f64::from(out[0]), 0.5, 0.08), "{out:?}");
    }

    #[test]
    fn magnified_plane_asks_for_oversampling() {
        let h = [3.0, 0.0, 0.0, 0.0, 3.0, 0.0, 0.0, 0.0, 1.0];
        let source = Rect::new(0.0, 0.0, 100.0, 100.0);
        let dest = visible_dest_bounds(&h, source, Rect::new(0.0, 0.0, 1000.0, 1000.0)).unwrap();
        let footprints = probe_footprints(&h, source, dest).unwrap();
        assert!(approx(footprints.areal_low, 1.0 / 3.0, 1e-9));
        assert_eq!(supersample_factor(footprints, 4), 3);
        assert_eq!(supersample_factor(footprints, 2), 2);
        let none = Footprints { max_axis: 1.0, areal_low: 2.0 };
        assert_eq!(supersample_factor(none, 4), 1);
    }

    #[test]
    fn clip_polygon_keeps_the_inside_half() {
        let square = rect_polygon(Rect::new(0.0, 0.0, 10.0, 10.0));
        let half = clip_polygon(&square, |p| p.x - 5.0);
        let bounds = bounding_rect(&half).unwrap();
        assert!(approx(bounds.x0, 5.0, 1e-12) && approx(bounds.x1, 10.0, 1e-12));
        assert!(clip_polygon(&square, |p| p.x - 50.0).is_empty());
    }
}
