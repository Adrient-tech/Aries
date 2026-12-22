//! Exact-area coverage for glyph masks.
//!
//! The reference engine on Linux rasterizes glyph masks with an exact area-coverage scanline
//! rasterizer (non-zero winding, 256 gray levels). This accumulation rasterizer computes the
//! same exact signed area per pixel: each edge adds its covered area to the cells it crosses,
//! and a running sum along each row yields the winding coverage, clamped to `0..=1`.

use crate::text::OutlineElement;

/// Curves are flattened until the chord deviates less than this many device pixels.
const FLATTEN_TOLERANCE: f32 = 1.0 / 64.0;

struct Accumulator {
    width: usize,
    height: usize,
    stride: usize,
    cells: Vec<f32>,
}

impl Accumulator {
    fn new(width: usize, height: usize) -> Self {
        let stride = width + 2;
        Self {
            width,
            height,
            stride,
            cells: vec![0.0; stride * height],
        }
    }

    /// Adds one edge, already in mask coordinates. Edges left of the mask are projected onto
    /// x = 0 and edges right of it onto x = width, which keeps the winding of every pixel.
    fn line(&mut self, p0: [f32; 2], p1: [f32; 2]) {
        let w = self.width as f32;
        // Split at x = 0 and x = width so each piece lies on one side of the boundaries.
        let mut cuts = vec![0.0_f32, 1.0];
        for boundary in [0.0, w] {
            let (a, b) = (p0[0] - boundary, p1[0] - boundary);
            if (a < 0.0) != (b < 0.0) && a != b {
                cuts.push(a / (a - b));
            }
        }
        cuts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let at = |t: f32| [p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t];
        for pair in cuts.windows(2) {
            let (a, b) = (at(pair[0]), at(pair[1]));
            let mid = (a[0] + b[0]) / 2.0;
            let clamp = |p: [f32; 2]| [p[0].clamp(0.0, w), p[1]];
            if mid < 0.0 || mid > w {
                // Fully outside horizontally: a vertical edge on the boundary.
                let x = mid.clamp(0.0, w);
                self.edge([x, a[1]], [x, b[1]]);
            } else {
                self.edge(clamp(a), clamp(b));
            }
        }
    }

    fn edge(&mut self, p0: [f32; 2], p1: [f32; 2]) {
        if (p0[1] - p1[1]).abs() <= f32::EPSILON {
            return;
        }
        let (dir, p0, p1) = if p0[1] < p1[1] {
            (1.0, p0, p1)
        } else {
            (-1.0, p1, p0)
        };
        let dxdy = (p1[0] - p0[0]) / (p1[1] - p0[1]);
        let y_start = p0[1].max(0.0);
        let y_end = p1[1].min(self.height as f32);
        if y_start >= y_end {
            return;
        }
        let mut x = p0[0] + (y_start - p0[1]) * dxdy;
        let first_row = y_start.floor() as usize;
        let last_row = (y_end.ceil() as usize).min(self.height);
        for row in first_row..last_row {
            let row_top = (row as f32).max(y_start);
            let row_bottom = ((row + 1) as f32).min(y_end);
            let dy = row_bottom - row_top;
            if dy <= 0.0 {
                continue;
            }
            let x_next = x + dxdy * dy;
            let d = dy * dir;
            let line = row * self.stride;
            let (x0, x1) = if x < x_next { (x, x_next) } else { (x_next, x) };
            let x0_floor = x0.floor();
            let x0i = x0_floor as usize;
            let x1_ceil = x1.ceil();
            let x1i = x1_ceil as usize;
            if x1i <= x0i + 1 {
                // The edge stays in one cell on this row.
                let xmf = 0.5 * (x + x_next) - x0_floor;
                self.cells[line + x0i] += d - d * xmf;
                self.cells[line + x0i + 1] += d * xmf;
            } else {
                let s = (x1 - x0).recip();
                let x0f = x0 - x0_floor;
                let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
                let x1f = x1 - x1_ceil + 1.0;
                let am = 0.5 * s * x1f * x1f;
                self.cells[line + x0i] += d * a0;
                if x1i == x0i + 2 {
                    self.cells[line + x0i + 1] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - x0f);
                    self.cells[line + x0i + 1] += d * (a1 - a0);
                    for xi in x0i + 2..x1i - 1 {
                        self.cells[line + xi] += d * s;
                    }
                    let a2 = a1 + (x1i - x0i - 3) as f32 * s;
                    self.cells[line + x1i - 1] += d * (1.0 - a2 - am);
                }
                self.cells[line + x1i] += d * am;
            }
            x = x_next;
        }
    }

    fn finish(self) -> Vec<u8> {
        let mut out = vec![0u8; self.width * self.height];
        for row in 0..self.height {
            let mut sum = 0.0_f32;
            for x in 0..self.width {
                sum += self.cells[row * self.stride + x];
                let coverage = sum.abs().min(1.0);
                out[row * self.width + x] = (coverage * 255.0 + 0.5) as u8;
            }
        }
        out
    }
}

fn flatten_quad(out: &mut Vec<[f32; 2]>, p0: [f32; 2], c: [f32; 2], p1: [f32; 2]) {
    let dd = ((p0[0] - 2.0 * c[0] + p1[0]).powi(2) + (p0[1] - 2.0 * c[1] + p1[1]).powi(2)).sqrt();
    let n = ((dd / (8.0 * FLATTEN_TOLERANCE)).sqrt().ceil() as usize).clamp(1, 256);
    for i in 1..=n {
        let t = i as f32 / n as f32;
        let u = 1.0 - t;
        out.push([
            u * u * p0[0] + 2.0 * u * t * c[0] + t * t * p1[0],
            u * u * p0[1] + 2.0 * u * t * c[1] + t * t * p1[1],
        ]);
    }
}

fn flatten_cubic(out: &mut Vec<[f32; 2]>, p0: [f32; 2], a: [f32; 2], b: [f32; 2], p1: [f32; 2]) {
    let dd = |p: [f32; 2], q: [f32; 2], r: [f32; 2]| {
        ((p[0] - 2.0 * q[0] + r[0]).powi(2) + (p[1] - 2.0 * q[1] + r[1]).powi(2)).sqrt()
    };
    let d = dd(p0, a, b).max(dd(a, b, p1));
    let n = ((3.0 * d / (4.0 * FLATTEN_TOLERANCE)).sqrt().ceil() as usize).clamp(1, 512);
    for i in 1..=n {
        let t = i as f32 / n as f32;
        let u = 1.0 - t;
        out.push([
            u * u * u * p0[0] + 3.0 * u * u * t * a[0] + 3.0 * u * t * t * b[0] + t * t * t * p1[0],
            u * u * u * p0[1] + 3.0 * u * u * t * a[1] + 3.0 * u * t * t * b[1] + t * t * t * p1[1],
        ]);
    }
}

/// Coverage mask (one byte per pixel) of `elements` mapped by `transform` into the device
/// region starting at `(origin_x, origin_y)`. Open contours are closed, as fills require.
pub fn glyph_coverage(
    elements: &[OutlineElement],
    transform: [f64; 6],
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let mut accumulator = Accumulator::new(width as usize, height as usize);
    let [a, b, c, d, e, f] = transform;
    let map = |p: [f32; 2]| -> [f32; 2] {
        let (x, y) = (f64::from(p[0]), f64::from(p[1]));
        [
            (a * x + c * y + e - f64::from(origin_x)) as f32,
            (b * x + d * y + f - f64::from(origin_y)) as f32,
        ]
    };
    let mut points: Vec<[f32; 2]> = Vec::new();
    let flush = |points: &mut Vec<[f32; 2]>, accumulator: &mut Accumulator| {
        if points.len() > 1 {
            let first = points[0];
            for pair in points.windows(2) {
                accumulator.line(pair[0], pair[1]);
            }
            accumulator.line(*points.last().expect("non-empty"), first);
        }
        points.clear();
    };
    for element in elements {
        match *element {
            OutlineElement::MoveTo(p) => {
                flush(&mut points, &mut accumulator);
                points.push(map(p));
            }
            OutlineElement::LineTo(p) => points.push(map(p)),
            OutlineElement::QuadTo(control, p) => {
                let start = points.last().copied().unwrap_or(map(control));
                flatten_quad(&mut points, start, map(control), map(p));
            }
            OutlineElement::CubicTo(c1, c2, p) => {
                let start = points.last().copied().unwrap_or(map(c1));
                flatten_cubic(&mut points, start, map(c1), map(c2), map(p));
            }
            OutlineElement::Close => flush(&mut points, &mut accumulator),
        }
    }
    flush(&mut points, &mut accumulator);
    accumulator.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<OutlineElement> {
        vec![
            OutlineElement::MoveTo([x0, y0]),
            OutlineElement::LineTo([x1, y0]),
            OutlineElement::LineTo([x1, y1]),
            OutlineElement::LineTo([x0, y1]),
            OutlineElement::Close,
        ]
    }

    #[test]
    fn half_covered_pixels_are_half_gray() {
        let mask = glyph_coverage(
            &square(0.5, 0.0, 2.0, 1.0),
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            0,
            0,
            3,
            1,
        );
        assert_eq!(mask, vec![128, 255, 0]);
    }

    #[test]
    fn shapes_partly_outside_the_mask_keep_their_winding() {
        let mask = glyph_coverage(
            &square(-5.0, 0.0, 1.0, 1.0),
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            0,
            0,
            2,
            1,
        );
        assert_eq!(mask, vec![255, 0]);
    }
}
