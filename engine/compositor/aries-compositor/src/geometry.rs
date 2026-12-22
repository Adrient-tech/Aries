//! Plain 2D geometry used by the layer tree. All values are CSS pixels unless a
//! type says otherwise; the compositor multiplies by the device scale only when
//! it picks a raster scale and when it draws.

use aries_ipc::{DecodeError, Decoder, Encoder, Wire};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }

    pub fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    pub fn from_size(size: Size) -> Self {
        Self::new(0.0, 0.0, size.width, size.height)
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn is_empty(self) -> bool {
        !(self.width > 0.0 && self.height > 0.0)
    }

    pub fn contains(self, point: Point) -> bool {
        point.x >= self.x && point.x < self.right() && point.y >= self.y && point.y < self.bottom()
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > x && bottom > y).then(|| Self::new(x, y, right - x, bottom - y))
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }

    pub fn translate(self, by: Point) -> Self {
        Self::new(self.x + by.x, self.y + by.y, self.width, self.height)
    }

    pub fn inflate(self, by: f32) -> Self {
        Self::new(self.x - by, self.y - by, self.width + 2.0 * by, self.height + 2.0 * by)
    }
}

/// Affine transform: `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub const fn translation(x: f32, y: f32) -> Self {
        Self { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: x, f: y }
    }

    pub const fn scale(x: f32, y: f32) -> Self {
        Self { a: x, b: 0.0, c: 0.0, d: y, e: 0.0, f: 0.0 }
    }

    pub fn rotation(radians: f32) -> Self {
        let (sin, cos) = radians.sin_cos();
        Self { a: cos, b: sin, c: -sin, d: cos, e: 0.0, f: 0.0 }
    }

    pub fn skew(x_radians: f32, y_radians: f32) -> Self {
        Self { a: 1.0, b: y_radians.tan(), c: x_radians.tan(), d: 1.0, e: 0.0, f: 0.0 }
    }

    pub fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    pub fn is_finite(&self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f].iter().all(|v| v.is_finite())
    }

    /// `self` applied after `inner` (so `inner` acts on points first).
    pub fn after(&self, inner: &Self) -> Self {
        Self {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            e: self.a * inner.e + self.c * inner.f + self.e,
            f: self.b * inner.e + self.d * inner.f + self.f,
        }
    }

    pub fn map_point(&self, p: Point) -> Point {
        Point::new(self.a * p.x + self.c * p.y + self.e, self.b * p.x + self.d * p.y + self.f)
    }

    pub fn determinant(&self) -> f32 {
        self.a * self.d - self.b * self.c
    }

    pub fn invert(&self) -> Option<Self> {
        let det = self.determinant();
        if !det.is_finite() || det.abs() < 1e-9 {
            return None;
        }
        let inv = 1.0 / det;
        let a = self.d * inv;
        let b = -self.b * inv;
        let c = -self.c * inv;
        let d = self.a * inv;
        Some(Self {
            a,
            b,
            c,
            d,
            e: -(a * self.e + c * self.f),
            f: -(b * self.e + d * self.f),
        })
    }

    /// Bounding box of the mapped rectangle.
    pub fn map_rect(&self, r: Rect) -> Rect {
        let corners = [
            self.map_point(Point::new(r.x, r.y)),
            self.map_point(Point::new(r.right(), r.y)),
            self.map_point(Point::new(r.right(), r.bottom())),
            self.map_point(Point::new(r.x, r.bottom())),
        ];
        let mut min = corners[0];
        let mut max = corners[0];
        for p in &corners[1..] {
            min.x = min.x.min(p.x);
            min.y = min.y.min(p.y);
            max.x = max.x.max(p.x);
            max.y = max.y.max(p.y);
        }
        Rect::new(min.x, min.y, max.x - min.x, max.y - min.y)
    }

    /// True when the transform only translates and scales (no rotation or skew).
    pub fn is_axis_aligned(&self) -> bool {
        self.b.abs() < 1e-6 && self.c.abs() < 1e-6
    }

    /// Decomposes into translation, rotation, scale and skew (2D, unmatrix
    /// style). `None` for a singular matrix.
    pub fn decompose(&self) -> Option<Decomposed> {
        let mut scale_x = (self.a * self.a + self.b * self.b).sqrt();
        if scale_x < 1e-9 {
            return None;
        }
        let (mut r0x, mut r0y) = (self.a / scale_x, self.b / scale_x);
        let mut skew = r0x * self.c + r0y * self.d;
        let (mut r1x, mut r1y) = (self.c - r0x * skew, self.d - r0y * skew);
        let scale_y = (r1x * r1x + r1y * r1y).sqrt();
        if scale_y < 1e-9 {
            return None;
        }
        r1x /= scale_y;
        r1y /= scale_y;
        skew /= scale_y;
        // A flip belongs to the scale, not the rotation.
        if r0x * r1y - r0y * r1x < 0.0 {
            scale_x = -scale_x;
            r0x = -r0x;
            r0y = -r0y;
            skew = -skew;
        }
        Some(Decomposed {
            translate: Point::new(self.e, self.f),
            angle: r0y.atan2(r0x),
            scale: Point::new(scale_x, scale_y),
            skew,
        })
    }
}

/// Result of [`Transform::decompose`], interpolated component-wise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decomposed {
    pub translate: Point,
    pub angle: f32,
    pub scale: Point,
    pub skew: f32,
}

impl Decomposed {
    pub fn recompose(&self) -> Transform {
        let rotation = Transform::rotation(self.angle);
        let skew = Transform { a: 1.0, b: 0.0, c: self.skew, d: 1.0, e: 0.0, f: 0.0 };
        let scale = Transform::scale(self.scale.x, self.scale.y);
        Transform::translation(self.translate.x, self.translate.y)
            .after(&rotation)
            .after(&skew)
            .after(&scale)
    }

    pub fn lerp(&self, to: &Self, t: f32) -> Self {
        // Take the short way around the circle.
        let mut delta = to.angle - self.angle;
        while delta > std::f32::consts::PI {
            delta -= std::f32::consts::TAU;
        }
        while delta < -std::f32::consts::PI {
            delta += std::f32::consts::TAU;
        }
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            translate: Point::new(mix(self.translate.x, to.translate.x), mix(self.translate.y, to.translate.y)),
            angle: self.angle + delta * t,
            scale: Point::new(mix(self.scale.x, to.scale.x), mix(self.scale.y, to.scale.y)),
            skew: mix(self.skew, to.skew),
        }
    }
}

fn put_f32(out: &mut Encoder, v: f32) {
    out.f64(f64::from(v));
}

fn get_f32(input: &mut Decoder<'_>) -> Result<f32, DecodeError> {
    let v = input.f64()?;
    // Reject NaN and infinities from an untrusted renderer.
    if v.is_finite() { Ok(v as f32) } else { Err(DecodeError::BadTag(0xff)) }
}

impl Wire for Point {
    fn encode(&self, out: &mut Encoder) {
        put_f32(out, self.x);
        put_f32(out, self.y);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self::new(get_f32(input)?, get_f32(input)?))
    }
}

impl Wire for Size {
    fn encode(&self, out: &mut Encoder) {
        put_f32(out, self.width);
        put_f32(out, self.height);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self::new(get_f32(input)?, get_f32(input)?))
    }
}

impl Wire for Rect {
    fn encode(&self, out: &mut Encoder) {
        put_f32(out, self.x);
        put_f32(out, self.y);
        put_f32(out, self.width);
        put_f32(out, self.height);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self::new(get_f32(input)?, get_f32(input)?, get_f32(input)?, get_f32(input)?))
    }
}

impl Wire for Transform {
    fn encode(&self, out: &mut Encoder) {
        for v in [self.a, self.b, self.c, self.d, self.e, self.f] {
            put_f32(out, v);
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            a: get_f32(input)?,
            b: get_f32(input)?,
            c: get_f32(input)?,
            d: get_f32(input)?,
            e: get_f32(input)?,
            f: get_f32(input)?,
        })
    }
}

pub(crate) fn wire_f32(out: &mut Encoder, v: f32) {
    put_f32(out, v);
}

pub(crate) fn read_f32(input: &mut Decoder<'_>) -> Result<f32, DecodeError> {
    get_f32(input)
}
