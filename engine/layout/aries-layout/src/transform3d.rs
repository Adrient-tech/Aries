//! CSS 3D transform math.
//!
//! Matrices use the row-vector convention of CSS Transforms (`m41/m42/m43`
//! hold the translation, `m14/m24/m34` the perspective terms). `a.then(b)`
//! applies `a` first and `b` second.
//!
//! Layout geometry (coordinate spaces, hit testing, CSSOM rects) is affine.
//! A 3D matrix is therefore projected onto the z = 0 plane: exactly when the
//! matrix has no perspective terms (orthographic rotateX/Y/Z, translateZ,
//! scaleZ), and by its first-order expansion at the box centre when a
//! perspective term is present. Paint draws such boxes as planes
//! (`paint/plane3d.rs`) and corrects that expansion to the exact projection.

use crate::LayoutTransform2D;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mat4(pub(crate) [[f64; 4]; 4]);

impl Mat4 {
    pub(crate) const IDENTITY: Self = Self([
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]);

    pub(crate) fn translation(x: f64, y: f64, z: f64) -> Self {
        let mut m = Self::IDENTITY;
        m.0[3][0] = x;
        m.0[3][1] = y;
        m.0[3][2] = z;
        m
    }

    pub(crate) fn scale(x: f64, y: f64, z: f64) -> Self {
        let mut m = Self::IDENTITY;
        m.0[0][0] = x;
        m.0[1][1] = y;
        m.0[2][2] = z;
        m
    }

    /// CSS `perspective(d)`: `m34 = -1/d`.
    pub(crate) fn perspective(distance: f64) -> Self {
        let mut m = Self::IDENTITY;
        if distance.is_finite() && distance > 0.0 {
            m.0[2][3] = -1.0 / distance;
        }
        m
    }

    /// CSS `rotate3d(x, y, z, angle)` for a not-necessarily-unit axis.
    pub(crate) fn rotation(x: f64, y: f64, z: f64, radians: f64) -> Self {
        let length = (x * x + y * y + z * z).sqrt();
        if length == 0.0 || !length.is_finite() {
            return Self::IDENTITY;
        }
        let (x, y, z) = (x / length, y / length, z / length);
        let (sin, cos) = radians.sin_cos();
        let t = 1.0 - cos;
        Self([
            [
                t * x * x + cos,
                t * x * y + z * sin,
                t * x * z - y * sin,
                0.0,
            ],
            [
                t * x * y - z * sin,
                t * y * y + cos,
                t * y * z + x * sin,
                0.0,
            ],
            [
                t * x * z + y * sin,
                t * y * z - x * sin,
                t * z * z + cos,
                0.0,
            ],
            [0.0, 0.0, 0.0, 1.0],
        ])
    }

    /// Applies `self` first and `next` second.
    pub(crate) fn then(self, next: Self) -> Self {
        let mut out = [[0.0; 4]; 4];
        for (row, out_row) in out.iter_mut().enumerate() {
            for (column, cell) in out_row.iter_mut().enumerate() {
                *cell = (0..4).map(|k| self.0[row][k] * next.0[k][column]).sum();
            }
        }
        Self(out)
    }

    /// Conjugates by a translation: `T(-origin) then self then T(origin)`.
    pub(crate) fn about(self, x: f64, y: f64, z: f64) -> Self {
        Self::translation(-x, -y, -z)
            .then(self)
            .then(Self::translation(x, y, z))
    }

    pub(crate) fn from_components(m: [f64; 16]) -> Self {
        Self([
            [m[0], m[1], m[2], m[3]],
            [m[4], m[5], m[6], m[7]],
            [m[8], m[9], m[10], m[11]],
            [m[12], m[13], m[14], m[15]],
        ])
    }

    pub(crate) fn is_finite(&self) -> bool {
        self.0.iter().flatten().all(|value| value.is_finite())
    }

    /// Maps (x, y, 0). Returns `None` when the point is at or behind the
    /// camera plane (w <= 0).
    fn map_plane_point(&self, x: f64, y: f64) -> Option<(f64, f64, f64, f64, f64)> {
        let m = &self.0;
        let px = x * m[0][0] + y * m[1][0] + m[3][0];
        let py = x * m[0][1] + y * m[1][1] + m[3][1];
        let w = x * m[0][3] + y * m[1][3] + m[3][3];
        (w > 1e-9).then_some((px, py, w, px / w, py / w))
    }

    /// Projects onto the plane as an affine map.
    ///
    /// Without perspective terms this is exact. With them, the first-order
    /// expansion about (`center_x`, `center_y`) is used. Returns the
    /// collapsed (zero) transform when the centre is behind the camera.
    pub(crate) fn project_to_2d(&self, center_x: f64, center_y: f64) -> LayoutTransform2D {
        let m = &self.0;
        if !self.is_finite() {
            return LayoutTransform2D::IDENTITY;
        }
        let has_perspective = m[0][3].abs() > 1e-12
            || m[1][3].abs() > 1e-12
            || (m[3][3] - 1.0).abs() > 1e-12;
        if !has_perspective {
            return LayoutTransform2D::new([
                m[0][0], m[0][1], m[1][0], m[1][1], m[3][0], m[3][1],
            ]);
        }
        let Some((px, py, w, fx, fy)) = self.map_plane_point(center_x, center_y) else {
            return LayoutTransform2D::new([0.0; 6]);
        };
        let w2 = w * w;
        let a = (m[0][0] * w - px * m[0][3]) / w2;
        let b = (m[0][1] * w - py * m[0][3]) / w2;
        let c = (m[1][0] * w - px * m[1][3]) / w2;
        let d = (m[1][1] * w - py * m[1][3]) / w2;
        let e = fx - a * center_x - c * center_y;
        let f = fy - b * center_x - d * center_y;
        LayoutTransform2D::new([a, b, c, d, e, f])
    }
}

/// True when the plane's front face points away from the viewer.
pub(crate) fn is_back_facing(projected: &LayoutTransform2D) -> bool {
    let [a, b, c, d, _, _] = projected.coefficients;
    a * d - b * c < 0.0
}

/// Collapsed transform used to hide a back-facing `backface-visibility:hidden`
/// subtree while keeping the layout geometry intact.
pub(crate) fn collapsed() -> LayoutTransform2D {
    LayoutTransform2D::new([0.0; 6])
}

/// Perspective inherited from the parent box, in the child's local frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ParentPerspective {
    pub(crate) distance: f64,
    pub(crate) origin_x: f64,
    pub(crate) origin_y: f64,
}

impl ParentPerspective {
    pub(crate) fn matrix(self) -> Mat4 {
        Mat4::perspective(self.distance).about(self.origin_x, self.origin_y, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orthographic_rotate_y_projects_exactly() {
        let m = Mat4::rotation(0.0, 1.0, 0.0, std::f64::consts::FRAC_PI_3);
        let t = m.project_to_2d(50.0, 50.0);
        assert!((t.coefficients[0] - 0.5).abs() < 1e-9);
        assert!(!is_back_facing(&t));
    }

    #[test]
    fn half_turn_is_back_facing() {
        let m = Mat4::rotation(0.0, 1.0, 0.0, std::f64::consts::PI);
        assert!(is_back_facing(&m.project_to_2d(0.0, 0.0)));
    }

    #[test]
    fn perspective_keeps_the_centre_fixed() {
        let m = Mat4::rotation(1.0, 0.0, 0.0, 0.5)
            .about(50.0, 50.0, 0.0)
            .then(Mat4::perspective(400.0).about(50.0, 50.0, 0.0));
        let t = m.project_to_2d(50.0, 50.0);
        let [a, b, c, d, e, f] = t.coefficients;
        assert!((a * 50.0 + c * 50.0 + e - 50.0).abs() < 1e-6);
        assert!((b * 50.0 + d * 50.0 + f - 50.0).abs() < 1e-6);
    }
}
