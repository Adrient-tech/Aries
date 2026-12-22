//! Canvas paint sources: solid colors, gradients and patterns.
//!
//! Gradients become the rasterizer's gradient shaders (stops interpolated in unpremultiplied
//! space, then premultiplied, as the reference library does by default). Patterns are sampled
//! with [`crate::image::Texture`] because they need decal (transparent) edges for `no-repeat`
//! axes and the canvas smoothing modes; their device-space colors are then painted through a
//! nearest-neighbour pattern shader with an identity mapping, which reproduces them exactly.

use std::cell::RefCell;
use std::rc::Rc;

use tiny_skia::{
    Color, FilterQuality, GradientStop, LinearGradient, Pixmap, Point, RadialGradient, Shader,
    SpreadMode, SweepGradient, Transform,
};

use crate::image::{ImageSmoothing, Texture, Tile, concat_affine, invert_affine, minification_of};

/// One gradient stop with a straight sRGB color in `0..=1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorStop {
    pub offset: f32,
    pub color: [f32; 4],
}

/// A `CanvasPattern`'s image and settings.
#[derive(Clone, Debug)]
pub struct PatternBrush {
    pub texture: Rc<RefCell<Texture>>,
    pub repeat_x: bool,
    pub repeat_y: bool,
    /// `CanvasPattern.setTransform` matrix, `[a, b, c, d, e, f]`.
    pub matrix: [f64; 6],
}

#[derive(Clone, Debug)]
pub enum Brush {
    /// Straight sRGB color in `0..=1`.
    Solid([f32; 4]),
    Linear {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        stops: Vec<ColorStop>,
    },
    Radial {
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
        stops: Vec<ColorStop>,
    },
    Conic {
        /// Radians, clockwise from the positive x axis.
        angle: f64,
        x: f64,
        y: f64,
        stops: Vec<ColorStop>,
    },
    Pattern(PatternBrush),
}

/// A brush resolved for one draw.
pub(crate) enum PreparedPaint {
    Shader(Shader<'static>),
    /// Device-space premultiplied colors covering the draw region.
    Colors(Pixmap),
    /// Paints nothing (empty gradient, degenerate geometry).
    Nothing,
}

pub(crate) fn affine_to_transform(m: [f64; 6]) -> Transform {
    Transform::from_row(
        m[0] as f32,
        m[1] as f32,
        m[2] as f32,
        m[3] as f32,
        m[4] as f32,
        m[5] as f32,
    )
}

fn gradient_stops(stops: &[ColorStop]) -> Option<Vec<GradientStop>> {
    if stops.is_empty() {
        return None;
    }
    Some(
        stops
            .iter()
            .map(|stop| {
                let [r, g, b, a] = stop.color.map(|v| v.clamp(0.0, 1.0));
                GradientStop::new(
                    stop.offset,
                    Color::from_rgba(r, g, b, a).unwrap_or(Color::TRANSPARENT),
                )
            })
            .collect(),
    )
}

impl Brush {
    /// Resolves the brush for a draw whose user-to-device transform (including the region
    /// offset) is `ctm`, over a device region `region = (x, y, width, height)` of the layer.
    pub(crate) fn prepare(
        &self,
        ctm: [f64; 6],
        global_alpha: f32,
        region: (i32, i32, u32, u32),
        smoothing: ImageSmoothing,
    ) -> PreparedPaint {
        let mut shader = match self {
            Self::Solid([r, g, b, a]) => {
                let color = Color::from_rgba(
                    r.clamp(0.0, 1.0),
                    g.clamp(0.0, 1.0),
                    b.clamp(0.0, 1.0),
                    a.clamp(0.0, 1.0),
                )
                .unwrap_or(Color::TRANSPARENT);
                Shader::SolidColor(color)
            }
            Self::Linear {
                x0,
                y0,
                x1,
                y1,
                stops,
            } => {
                // A zero-length gradient line paints nothing.
                if x0 == x1 && y0 == y1 {
                    return PreparedPaint::Nothing;
                }
                let Some(stops) = gradient_stops(stops) else {
                    return PreparedPaint::Nothing;
                };
                match LinearGradient::new(
                    Point::from_xy(*x0 as f32, *y0 as f32),
                    Point::from_xy(*x1 as f32, *y1 as f32),
                    stops,
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    Some(shader) => shader,
                    None => return PreparedPaint::Nothing,
                }
            }
            Self::Radial {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
                stops,
            } => {
                // Identical circles paint nothing.
                if x0 == x1 && y0 == y1 && r0 == r1 {
                    return PreparedPaint::Nothing;
                }
                let Some(stops) = gradient_stops(stops) else {
                    return PreparedPaint::Nothing;
                };
                match RadialGradient::new(
                    Point::from_xy(*x0 as f32, *y0 as f32),
                    *r0 as f32,
                    Point::from_xy(*x1 as f32, *y1 as f32),
                    *r1 as f32,
                    stops,
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    Some(shader) => shader,
                    None => return PreparedPaint::Nothing,
                }
            }
            Self::Conic { angle, x, y, stops } => {
                let Some(stops) = gradient_stops(stops) else {
                    return PreparedPaint::Nothing;
                };
                // A sweep from 0 to 360 degrees, rotated by the start angle around the center.
                let rotation =
                    Transform::from_rotate_at(angle.to_degrees() as f32, *x as f32, *y as f32);
                match SweepGradient::new(
                    Point::from_xy(*x as f32, *y as f32),
                    0.0,
                    360.0,
                    stops,
                    SpreadMode::Pad,
                    rotation,
                ) {
                    Some(shader) => shader,
                    None => return PreparedPaint::Nothing,
                }
            }
            Self::Pattern(pattern) => {
                return pattern.prepare(ctm, global_alpha, region, smoothing);
            }
        };
        shader.apply_opacity(global_alpha);
        PreparedPaint::Shader(shader)
    }
}

impl PatternBrush {
    fn prepare(
        &self,
        ctm: [f64; 6],
        global_alpha: f32,
        (origin_x, origin_y, width, height): (i32, i32, u32, u32),
        smoothing: ImageSmoothing,
    ) -> PreparedPaint {
        // Device pixel -> pattern texel: inverse(ctm * matrix).
        let Some(device_to_pattern) = invert_affine(concat_affine(ctm, self.matrix)) else {
            return PreparedPaint::Nothing;
        };
        let Some(mut pixmap) = Pixmap::new(width.max(1), height.max(1)) else {
            return PreparedPaint::Nothing;
        };
        let minification = minification_of(device_to_pattern);
        let tile_x = if self.repeat_x { Tile::Repeat } else { Tile::Decal };
        let tile_y = if self.repeat_y { Tile::Repeat } else { Tile::Decal };
        let mut texture = self.texture.borrow_mut();
        let m = device_to_pattern;
        let data = pixmap.data_mut();
        for y in 0..height as usize {
            for x in 0..width as usize {
                let px = f64::from(origin_x) + x as f64 + 0.5;
                let py = f64::from(origin_y) + y as f64 + 0.5;
                let u = m[0] * px + m[2] * py + m[4];
                let v = m[1] * px + m[3] * py + m[5];
                let color = texture.sample(u, v, tile_x, tile_y, smoothing, minification);
                let i = (y * width as usize + x) * 4;
                let alpha = (color[3].clamp(0.0, 255.0) * global_alpha).clamp(0.0, 255.0);
                let scale = if color[3] > 0.0 { alpha / color[3] } else { 0.0 };
                for k in 0..3 {
                    data[i + k] = ((color[k] * scale).clamp(0.0, alpha) + 0.5) as u8;
                }
                data[i + 3] = (alpha + 0.5) as u8;
            }
        }
        PreparedPaint::Colors(pixmap)
    }
}

/// A shader that reproduces `colors` (device pixels starting at the region origin) exactly
/// when the path is filled with transform `ctm`.
pub(crate) fn colors_shader(colors: &Pixmap, ctm: Transform) -> Option<Shader<'_>> {
    let local = ctm.invert()?;
    Some(tiny_skia::Pattern::new(
        colors.as_ref(),
        SpreadMode::Pad,
        FilterQuality::Nearest,
        1.0,
        local,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_degenerate_gradients_paint_nothing() {
        let linear = Brush::Linear {
            x0: 1.0,
            y0: 1.0,
            x1: 1.0,
            y1: 1.0,
            stops: vec![ColorStop {
                offset: 0.0,
                color: [1.0, 0.0, 0.0, 1.0],
            }],
        };
        assert!(matches!(
            linear.prepare([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 1.0, (0, 0, 1, 1), ImageSmoothing::Low),
            PreparedPaint::Nothing
        ));
        let empty = Brush::Linear {
            x0: 0.0,
            y0: 0.0,
            x1: 1.0,
            y1: 0.0,
            stops: vec![],
        };
        assert!(matches!(
            empty.prepare([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 1.0, (0, 0, 1, 1), ImageSmoothing::Low),
            PreparedPaint::Nothing
        ));
    }

    #[test]
    fn no_repeat_pattern_is_transparent_outside_the_image() {
        let texture = Texture::from_straight(&[255, 0, 0, 255], 1, 1).unwrap();
        let brush = PatternBrush {
            texture: Rc::new(RefCell::new(texture)),
            repeat_x: false,
            repeat_y: false,
            matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        };
        let PreparedPaint::Colors(colors) = brush.prepare(
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            1.0,
            (0, 0, 2, 1),
            ImageSmoothing::Off,
        ) else {
            panic!("pattern colors");
        };
        assert_eq!(&colors.data()[0..4], &[255, 0, 0, 255]);
        assert_eq!(&colors.data()[4..8], &[0, 0, 0, 0]);
    }
}
