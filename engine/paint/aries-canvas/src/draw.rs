//! The Canvas 2D drawing model: every drawing operation goes through one pipeline.
//!
//! 1. The operation's coverage (path fill, stroke, glyph mask or image rectangle) and its paint
//!    (color, gradient, pattern or image colors) are rendered with the rasterizer.
//! 2. With a `filter`, a shadow, or a composite operation that changes pixels outside the shape
//!    (`source-in`, `source-out`, `destination-in`, `destination-atop`, `copy`), the source is
//!    first drawn into a transparent layer; the filter runs on that layer, the shadow is derived
//!    from it, and the layer is composited as a whole.
//! 3. Shadow, then shape, are composited with `globalCompositeOperation`, restricted by the clip.
//!
//! Pixels are composited in premultiplied form. The storage keeps the unpremultiplied form of
//! each premultiplied pixel, which is lossless (see [`crate::premul`]), so the observable bitmap
//! is exactly the premultiplied one.

use tiny_skia::{
    FillRule, FilterQuality, IntSize, LineCap, LineJoin, Mask, Paint, Path, PathBuilder, Pixmap,
    PixmapPaint, Rect, Shader, Stroke, StrokeDash, Transform,
};

use crate::composite::CompositeOp;
use crate::effects::{Shadow, shadow_layer};
use crate::glyph_raster::glyph_coverage;
use crate::image::{
    ImageSmoothing, Texture, draw_image_colors, invert_affine, pixel_aligned_image_coverage,
};
use crate::premul::{premultiply_pixel, unpremultiply_pixel};
use crate::shader::{Brush, PreparedPaint, affine_to_transform, colors_shader};
use crate::text::{OutlineElement, TextOutline};
use crate::types::{DrawImageBlit, surface_matches_len};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cap {
    #[default]
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Join {
    #[default]
    Miter,
    Round,
    Bevel,
}

/// `lineWidth`, `lineCap`, `lineJoin`, `miterLimit`, `setLineDash` and `lineDashOffset`.
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
    pub width: f32,
    pub cap: Cap,
    pub join: Join,
    pub miter_limit: f32,
    pub dash: Vec<f32>,
    pub dash_offset: f32,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            width: 1.0,
            cap: Cap::Butt,
            join: Join::Miter,
            miter_limit: 10.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        }
    }
}

impl StrokeStyle {
    fn to_rasterizer(&self) -> Stroke {
        // The dash list repeats when it has an odd number of entries; an all-zero list is solid.
        let mut dash = self.dash.clone();
        if dash.len() % 2 == 1 {
            dash.extend_from_within(..);
        }
        let dash = (!dash.is_empty() && dash.iter().any(|v| *v > 0.0))
            .then(|| StrokeDash::new(dash, self.dash_offset))
            .flatten();
        Stroke {
            width: self.width,
            miter_limit: self.miter_limit,
            line_cap: match self.cap {
                Cap::Butt => LineCap::Butt,
                Cap::Round => LineCap::Round,
                Cap::Square => LineCap::Square,
            },
            line_join: match self.join {
                Join::Miter => LineJoin::Miter,
                Join::Round => LineJoin::Round,
                Join::Bevel => LineJoin::Bevel,
            },
            dash,
        }
    }
}

/// One `clip()` region, in the coordinate space given by `transform`.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipPath {
    pub elements: Vec<OutlineElement>,
    pub transform: [f64; 6],
    pub even_odd: bool,
}

/// Runs the `filter` list on a premultiplied layer whose top-left pixel is the canvas pixel
/// `(origin_x, origin_y)`.
pub type FilterRunner<'a> = &'a mut dyn FnMut(&mut Pixmap, i32, i32);

/// The drawing state that applies to every operation.
pub struct DrawState<'a> {
    pub op: CompositeOp,
    pub global_alpha: f32,
    pub shadow: Option<Shadow>,
    pub clips: &'a [ClipPath],
    pub filter: Option<FilterRunner<'a>>,
    /// How far (device pixels) the filter can paint outside the source; infinite means
    /// anywhere (referenced SVG filters).
    pub filter_outset: f32,
    /// `imageSmoothingEnabled` / `imageSmoothingQuality`, for patterns and images.
    pub smoothing: ImageSmoothing,
}

/// The canvas bitmap.
pub struct Surface<'a> {
    pub pixels: &'a mut [u8],
    pub width: u32,
    pub height: u32,
    /// `alpha: false` contexts: every stored pixel keeps alpha 255 and its premultiplied color
    /// (the drawing composited onto black).
    pub opaque: bool,
}

/// Builds a rasterizer path; `None` when the path has no segments.
pub fn build_path(elements: &[OutlineElement]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    for element in elements {
        match *element {
            OutlineElement::MoveTo([x, y]) => builder.move_to(x, y),
            OutlineElement::LineTo([x, y]) => builder.line_to(x, y),
            OutlineElement::QuadTo([cx, cy], [x, y]) => builder.quad_to(cx, cy, x, y),
            OutlineElement::CubicTo([ax, ay], [bx, by], [x, y]) => {
                builder.cubic_to(ax, ay, bx, by, x, y)
            }
            OutlineElement::Close => builder.close(),
        }
    }
    builder.finish()
}

fn offset_affine(m: [f64; 6], x: i32, y: i32) -> [f64; 6] {
    [m[0], m[1], m[2], m[3], m[4] - f64::from(x), m[5] - f64::from(y)]
}

fn transformed_bounds(bounds: Rect, m: [f64; 6]) -> [f64; 4] {
    let corners = [
        (bounds.left(), bounds.top()),
        (bounds.right(), bounds.top()),
        (bounds.left(), bounds.bottom()),
        (bounds.right(), bounds.bottom()),
    ];
    let mut out = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for (x, y) in corners {
        let (x, y) = (f64::from(x), f64::from(y));
        let px = m[0] * x + m[2] * y + m[4];
        let py = m[1] * x + m[3] * y + m[5];
        out = [out[0].min(px), out[1].min(py), out[2].max(px), out[3].max(py)];
    }
    out
}

/// What decides which pixels a drawing operation touches.
enum Coverage<'a> {
    Fill { path: &'a Path, rule: FillRule },
    Stroke { path: &'a Path, stroke: Stroke },
    /// Precomputed coverage, one byte per region pixel.
    Mask(Vec<u8>),
}

/// The pipeline shared by every drawing operation. `ink` is the device bounding box
/// `[left, top, right, bottom]` of the source, `None` when unknown (whole canvas).
fn render<'p>(
    surface: &mut Surface<'_>,
    state: &mut DrawState<'_>,
    ink: Option<[f64; 4]>,
    ctm: [f64; 6],
    paint: &dyn Fn([f64; 6], (i32, i32, u32, u32)) -> PreparedPaint,
    coverage: &dyn Fn([f64; 6], (i32, i32, u32, u32)) -> Option<Coverage<'p>>,
) {
    let (width, height) = (surface.width, surface.height);
    if width == 0 || height == 0 || !surface_matches_len(surface.pixels, width, height) {
        return;
    }
    let whole = state.op.affects_outside_source();
    let mut outset = 1.0_f64 + f64::from(state.filter_outset);
    let region = match ink {
        Some(mut ink) if !whole && outset.is_finite() => {
            if let Some(shadow) = &state.shadow {
                let reach = f64::from(shadow.blur) * 1.5;
                let moved = [
                    ink[0] + f64::from(shadow.offset_x),
                    ink[1] + f64::from(shadow.offset_y),
                    ink[2] + f64::from(shadow.offset_x),
                    ink[3] + f64::from(shadow.offset_y),
                ];
                ink = [
                    ink[0].min(moved[0]),
                    ink[1].min(moved[1]),
                    ink[2].max(moved[2]),
                    ink[3].max(moved[3]),
                ];
                outset += reach;
            }
            let left = (ink[0] - outset).floor().max(0.0);
            let top = (ink[1] - outset).floor().max(0.0);
            let right = (ink[2] + outset).ceil().min(f64::from(width));
            let bottom = (ink[3] + outset).ceil().min(f64::from(height));
            if !(left < right && top < bottom) {
                return;
            }
            (left as i32, top as i32, (right - left) as u32, (bottom - top) as u32)
        }
        _ => (0, 0, width, height),
    };
    let (rx, ry, rw, rh) = region;
    let local = offset_affine(ctm, rx, ry);

    // Clip coverage for the region.
    let clip_mask = if state.clips.is_empty() {
        None
    } else {
        let Some(mut mask) = Mask::new(rw, rh) else {
            return;
        };
        for (index, clip) in state.clips.iter().enumerate() {
            let rule = if clip.even_odd {
                FillRule::EvenOdd
            } else {
                FillRule::Winding
            };
            let transform = affine_to_transform(offset_affine(clip.transform, rx, ry));
            // An empty clip path clips everything away.
            let Some(path) = build_path(&clip.elements) else {
                return;
            };
            if index == 0 {
                mask.fill_path(&path, rule, true, transform);
            } else {
                mask.intersect_path(&path, rule, true, transform);
            }
        }
        Some(mask)
    };

    let prepared = paint(local, region);
    if matches!(prepared, PreparedPaint::Nothing) && !whole {
        return;
    }
    let Some(coverage) = coverage(local, region) else {
        return;
    };

    // Region of the canvas in premultiplied form.
    let Some(mut destination) = read_region(surface, region) else {
        return;
    };

    let local_transform = affine_to_transform(local);
    let draw_source = |target: &mut Pixmap, blend: tiny_skia::BlendMode, mask: Option<&Mask>| {
        let shader_transform = match coverage {
            Coverage::Mask(_) => Transform::identity(),
            _ => local_transform,
        };
        let shader: Shader<'_> = match &prepared {
            PreparedPaint::Shader(shader) => shader.clone(),
            PreparedPaint::Colors(colors) => match colors_shader(colors, shader_transform) {
                Some(shader) => shader,
                None => return,
            },
            PreparedPaint::Nothing => return,
        };
        let paint = Paint {
            shader,
            blend_mode: blend,
            anti_alias: true,
            ..Paint::default()
        };
        match &coverage {
            Coverage::Fill { path, rule } => {
                target.fill_path(path, &paint, *rule, local_transform, mask);
            }
            Coverage::Stroke { path, stroke } => {
                target.stroke_path(path, &paint, stroke, local_transform, mask);
            }
            Coverage::Mask(bytes) => {
                let mut combined = bytes.clone();
                if let Some(mask) = mask {
                    for (value, clip) in combined.iter_mut().zip(mask.data()) {
                        *value = crate::premul::mul_div255_round(*value, *clip);
                    }
                }
                let Some(size) = IntSize::from_wh(rw, rh) else {
                    return;
                };
                let Some(combined) = Mask::from_vec(combined, size) else {
                    return;
                };
                if let Some(rect) = Rect::from_xywh(0.0, 0.0, rw as f32, rh as f32) {
                    let paint = Paint {
                        anti_alias: false,
                        ..paint
                    };
                    target.fill_rect(rect, &paint, Transform::identity(), Some(&combined));
                }
            }
        }
    };

    let blend = state.op.blend_mode();
    let layered = whole || state.filter.is_some() || state.shadow.is_some();
    if layered {
        let Some(mut layer) = Pixmap::new(rw, rh) else {
            return;
        };
        draw_source(&mut layer, tiny_skia::BlendMode::SourceOver, None);
        if let Some(filter) = state.filter.as_mut() {
            (**filter)(&mut layer, rx, ry);
        }
        if let Some(shadow) = &state.shadow
            && let Some(size) = IntSize::from_wh(rw, rh)
            && let Some(shadow) =
                Pixmap::from_vec(shadow_layer(layer.data(), rw, rh, shadow), size)
        {
            destination.draw_pixmap(
                0,
                0,
                shadow.as_ref(),
                &PixmapPaint {
                    opacity: 1.0,
                    blend_mode: blend,
                    quality: FilterQuality::Nearest,
                },
                Transform::identity(),
                clip_mask.as_ref(),
            );
        }
        if whole || state.filter.is_some() {
            destination.draw_pixmap(
                0,
                0,
                layer.as_ref(),
                &PixmapPaint {
                    opacity: 1.0,
                    blend_mode: blend,
                    quality: FilterQuality::Nearest,
                },
                Transform::identity(),
                clip_mask.as_ref(),
            );
        } else {
            // A shadow alone does not change how the shape itself is drawn.
            draw_source(&mut destination, blend, clip_mask.as_ref());
        }
    } else {
        draw_source(&mut destination, blend, clip_mask.as_ref());
    }
    write_region(surface, region, &destination);
}

fn read_region(surface: &Surface<'_>, (x, y, w, h): (i32, i32, u32, u32)) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(w, h)?;
    let stride = surface.width as usize * 4;
    let row_bytes = w as usize * 4;
    let data = pixmap.data_mut();
    for row in 0..h as usize {
        let start = (y as usize + row) * stride + x as usize * 4;
        let source = &surface.pixels[start..start + row_bytes];
        let target = &mut data[row * row_bytes..(row + 1) * row_bytes];
        for (t, s) in target
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(source.as_chunks::<4>().0)
        {
            *t = premultiply_pixel(*s);
        }
    }
    Some(pixmap)
}

fn write_region(surface: &mut Surface<'_>, (x, y, w, h): (i32, i32, u32, u32), pixmap: &Pixmap) {
    let stride = surface.width as usize * 4;
    let row_bytes = w as usize * 4;
    let data = pixmap.data();
    for row in 0..h as usize {
        let start = (y as usize + row) * stride + x as usize * 4;
        let target = &mut surface.pixels[start..start + row_bytes];
        let source = &data[row * row_bytes..(row + 1) * row_bytes];
        for (t, s) in target
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(source.as_chunks::<4>().0)
        {
            *t = if surface.opaque {
                [s[0], s[1], s[2], 255]
            } else {
                unpremultiply_pixel(*s)
            };
        }
    }
}

fn brush_paint<'b>(
    brush: &'b Brush,
    global_alpha: f32,
    smoothing: ImageSmoothing,
) -> impl Fn([f64; 6], (i32, i32, u32, u32)) -> PreparedPaint + 'b {
    move |local, region| brush.prepare(local, global_alpha, region, smoothing)
}

/// `fill()`, `fill(path)`, `fillRect()`.
pub fn fill_path(
    surface: &mut Surface<'_>,
    state: &mut DrawState<'_>,
    elements: &[OutlineElement],
    even_odd: bool,
    ctm: [f64; 6],
    brush: &Brush,
) {
    let Some(path) = build_path(elements) else {
        return;
    };
    let ink = transformed_bounds(path.bounds(), ctm);
    let rule = if even_odd {
        FillRule::EvenOdd
    } else {
        FillRule::Winding
    };
    let paint = brush_paint(brush, state.global_alpha, state.smoothing);
    render(surface, state, Some(ink), ctm, &paint, &|_, _| {
        Some(Coverage::Fill { path: &path, rule })
    });
}

/// `stroke()`, `stroke(path)`, `strokeRect()`.
pub fn stroke_path(
    surface: &mut Surface<'_>,
    state: &mut DrawState<'_>,
    elements: &[OutlineElement],
    style: &StrokeStyle,
    ctm: [f64; 6],
    brush: &Brush,
) {
    let Some(path) = build_path(elements) else {
        return;
    };
    if !(style.width > 0.0) || !style.width.is_finite() {
        return;
    }
    let stroke = style.to_rasterizer();
    // Square caps and miter joins reach at most width/2 * max(miter, sqrt 2) from the path.
    let reach = f64::from(style.width) / 2.0 * f64::from(style.miter_limit.max(1.5));
    let bounds = path.bounds();
    let scale = (ctm[0].hypot(ctm[1])).max(ctm[2].hypot(ctm[3]));
    let ink = transformed_bounds(bounds, ctm);
    let ink = [
        ink[0] - reach * scale,
        ink[1] - reach * scale,
        ink[2] + reach * scale,
        ink[3] + reach * scale,
    ];
    let paint = brush_paint(brush, state.global_alpha, state.smoothing);
    render(surface, state, Some(ink), ctm, &paint, &|_, _| {
        Some(Coverage::Stroke {
            path: &path,
            stroke: stroke.clone(),
        })
    });
}

/// `fillText()`: glyph masks with exact area coverage when the text is hinted on the device
/// grid, path fills otherwise; synthetic bold widens the outline.
pub fn fill_text(
    surface: &mut Surface<'_>,
    state: &mut DrawState<'_>,
    text: &TextOutline,
    ctm: [f64; 6],
    brush: &Brush,
) {
    if let Some(path) = build_path(&text.elements) {
        let ink = transformed_bounds(path.bounds(), ctm);
        let grow = f64::from(text.embolden) * ctm[0].hypot(ctm[1]).max(ctm[2].hypot(ctm[3]));
        let ink = [ink[0] - grow, ink[1] - grow, ink[2] + grow, ink[3] + grow];
        let paint = brush_paint(brush, state.global_alpha, state.smoothing);
        let bold = (text.embolden > 0.0).then(|| {
            path.stroke(
                &Stroke {
                    width: text.embolden,
                    ..Stroke::default()
                },
                1.0,
            )
        });
        let bold = bold.flatten();
        render(surface, state, Some(ink), ctm, &paint, &|local, (rx, ry, rw, rh)| {
            if text.glyph_masks {
                // Exact-area glyph coverage; synthetic bold is the union with the widened
                // outline.
                let mut mask = glyph_coverage(&text.elements, ctm, rx, ry, rw, rh);
                if let Some(bold) = &bold {
                    let widened = path_elements(bold);
                    let extra = glyph_coverage(&widened, ctm, rx, ry, rw, rh);
                    for (value, add) in mask.iter_mut().zip(extra) {
                        *value = (*value).max(add);
                    }
                }
                Some(Coverage::Mask(mask))
            } else if let Some(bold) = &bold {
                let mut mask = Mask::new(rw, rh)?;
                let transform = affine_to_transform(local);
                mask.fill_path(&path, FillRule::Winding, true, transform);
                let mut extra = Mask::new(rw, rh)?;
                extra.fill_path(bold, FillRule::Winding, true, transform);
                let mut bytes = mask.data().to_vec();
                for (value, add) in bytes.iter_mut().zip(extra.data()) {
                    *value = (*value).max(*add);
                }
                Some(Coverage::Mask(bytes))
            } else {
                Some(Coverage::Fill {
                    path: &path,
                    rule: FillRule::Winding,
                })
            }
        });
    }
    draw_glyph_bitmaps(surface, state, text, ctm);
}

/// `strokeText()`: glyph outlines stroked as paths (synthetic bold widens the stroke).
pub fn stroke_text(
    surface: &mut Surface<'_>,
    state: &mut DrawState<'_>,
    text: &TextOutline,
    style: &StrokeStyle,
    ctm: [f64; 6],
    brush: &Brush,
) {
    let mut style = style.clone();
    style.width += text.embolden;
    stroke_path(surface, state, &text.elements, &style, ctm, brush);
}

/// Color emoji bitmaps, drawn like images with the current alpha, effects and composite.
fn draw_glyph_bitmaps(
    surface: &mut Surface<'_>,
    state: &mut DrawState<'_>,
    text: &TextOutline,
    ctm: [f64; 6],
) {
    for bitmap in &text.bitmaps {
        let Some(mut texture) = Texture::from_straight(&bitmap.rgba, bitmap.width, bitmap.height)
        else {
            continue;
        };
        let [x, y, w, h] = bitmap.rect;
        let Some(blit) = DrawImageBlit::new(
            0.0,
            0.0,
            f64::from(bitmap.width),
            f64::from(bitmap.height),
            x,
            y,
            w,
            h,
        ) else {
            continue;
        };
        let smoothing = state.smoothing;
        // Emoji are smoothed even when image smoothing is off.
        state.smoothing = ImageSmoothing::Low;
        draw_image(surface, state, &mut texture, blit, ctm);
        state.smoothing = smoothing;
    }
}

/// Converts a rasterizer path back to outline elements.
fn path_elements(path: &Path) -> Vec<OutlineElement> {
    use tiny_skia::PathSegment;
    path.segments()
        .map(|segment| match segment {
            PathSegment::MoveTo(p) => OutlineElement::MoveTo([p.x, p.y]),
            PathSegment::LineTo(p) => OutlineElement::LineTo([p.x, p.y]),
            PathSegment::QuadTo(c, p) => OutlineElement::QuadTo([c.x, c.y], [p.x, p.y]),
            PathSegment::CubicTo(a, b, p) => {
                OutlineElement::CubicTo([a.x, a.y], [b.x, b.y], [p.x, p.y])
            }
            PathSegment::Close => OutlineElement::Close,
        })
        .collect()
}

/// `drawImage()`. `blit` is in the source bitmap's pixel space; `texture` is premultiplied.
pub fn draw_image(
    surface: &mut Surface<'_>,
    state: &mut DrawState<'_>,
    texture: &mut Texture,
    mut blit: DrawImageBlit,
    ctm: [f64; 6],
) {
    if invert_affine(ctm).is_none() {
        return;
    }
    // Clip the source rectangle to the bitmap and shrink the destination with it.
    let (sw, sh) = (f64::from(texture.width()), f64::from(texture.height()));
    let left = blit.source_x.max(0.0);
    let top = blit.source_y.max(0.0);
    let right = (blit.source_x + blit.source_width).min(sw);
    let bottom = (blit.source_y + blit.source_height).min(sh);
    if !(left < right && top < bottom) {
        return;
    }
    let ratio_x = blit.dest_width / blit.source_width;
    let ratio_y = blit.dest_height / blit.source_height;
    blit = DrawImageBlit {
        source_x: left,
        source_y: top,
        source_width: right - left,
        source_height: bottom - top,
        dest_x: blit.dest_x + (left - blit.source_x) * ratio_x,
        dest_y: blit.dest_y + (top - blit.source_y) * ratio_y,
        dest_width: (right - left) * ratio_x,
        dest_height: (bottom - top) * ratio_y,
    };
    let dest = [blit.dest_x, blit.dest_y, blit.dest_width, blit.dest_height];
    let Some(rect) = Rect::from_xywh(
        dest[0] as f32,
        dest[1] as f32,
        dest[2] as f32,
        dest[3] as f32,
    ) else {
        return;
    };
    let mut builder = PathBuilder::new();
    builder.push_rect(rect);
    let Some(path) = builder.finish() else {
        return;
    };
    let ink = transformed_bounds(rect, ctm);
    let global_alpha = state.global_alpha;
    let smoothing = state.smoothing;
    let texture = std::cell::RefCell::new(texture);
    let paint = |_local: [f64; 6], (rx, ry, rw, rh): (i32, i32, u32, u32)| {
        let mut colors = draw_image_colors(
            &mut **texture.borrow_mut(),
            blit,
            ctm,
            rx,
            ry,
            rw,
            rh,
            smoothing,
        );
        if global_alpha < 1.0 {
            for value in &mut colors {
                *value = ((f32::from(*value) * global_alpha) + 0.5) as u8;
            }
        }
        IntSize::from_wh(rw, rh)
            .and_then(|size| Pixmap::from_vec(colors, size))
            .map_or(PreparedPaint::Nothing, PreparedPaint::Colors)
    };
    render(surface, state, Some(ink), ctm, &paint, &|_, (rx, ry, rw, rh)| {
        // Rectilinear images of at least one device pixel are drawn without antialiasing.
        match pixel_aligned_image_coverage(ctm, dest, rx, ry, rw, rh) {
            Some(mask) => Some(Coverage::Mask(mask)),
            None => Some(Coverage::Fill {
                path: &path,
                rule: FillRule::Winding,
            }),
        }
    });
}

/// `clearRect()`: clears to transparent black through the transform and the clip only.
pub fn clear_rect(
    surface: &mut Surface<'_>,
    clips: &[ClipPath],
    rect: [f64; 4],
    ctm: [f64; 6],
) {
    let Some(rect) = Rect::from_xywh(
        rect[0] as f32,
        rect[1] as f32,
        rect[2] as f32,
        rect[3] as f32,
    ) else {
        return;
    };
    let mut builder = PathBuilder::new();
    builder.push_rect(rect);
    let Some(path) = builder.finish() else {
        return;
    };
    let mut state = DrawState {
        op: CompositeOp::DestinationOut,
        global_alpha: 1.0,
        shadow: None,
        clips,
        filter: None,
        filter_outset: 0.0,
        smoothing: ImageSmoothing::Low,
    };
    let ink = transformed_bounds(rect, ctm);
    let black = Brush::Solid([0.0, 0.0, 0.0, 1.0]);
    let paint = brush_paint(&black, 1.0, ImageSmoothing::Low);
    render(surface, &mut state, Some(ink), ctm, &paint, &|_, _| {
        Some(Coverage::Fill {
            path: &path,
            rule: FillRule::Winding,
        })
    });
}

/// Winding number of the (implicitly closed) path at `(x, y)`, with curves flattened finely.
fn winding_at(elements: &[OutlineElement], x: f32, y: f32) -> i32 {
    let mut winding = 0;
    let mut add = |a: [f32; 2], b: [f32; 2]| {
        if a[1] <= y {
            if b[1] > y && (b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1]) > 0.0 {
                winding += 1;
            }
        } else if b[1] <= y && (b[0] - a[0]) * (y - a[1]) - (x - a[0]) * (b[1] - a[1]) < 0.0 {
            winding -= 1;
        }
    };
    let mut start = [0.0_f32; 2];
    let mut current = [0.0_f32; 2];
    let mut open = false;
    for element in elements {
        match *element {
            OutlineElement::MoveTo(p) => {
                if open {
                    add(current, start);
                }
                start = p;
                current = p;
                open = true;
            }
            OutlineElement::LineTo(p) => {
                add(current, p);
                current = p;
            }
            OutlineElement::QuadTo(c, p) => {
                let mut previous = current;
                for i in 1..=32 {
                    let t = i as f32 / 32.0;
                    let u = 1.0 - t;
                    let q = [
                        u * u * current[0] + 2.0 * u * t * c[0] + t * t * p[0],
                        u * u * current[1] + 2.0 * u * t * c[1] + t * t * p[1],
                    ];
                    add(previous, q);
                    previous = q;
                }
                current = p;
            }
            OutlineElement::CubicTo(a, b, p) => {
                let mut previous = current;
                for i in 1..=48 {
                    let t = i as f32 / 48.0;
                    let u = 1.0 - t;
                    let q = [
                        u * u * u * current[0]
                            + 3.0 * u * u * t * a[0]
                            + 3.0 * u * t * t * b[0]
                            + t * t * t * p[0],
                        u * u * u * current[1]
                            + 3.0 * u * u * t * a[1]
                            + 3.0 * u * t * t * b[1]
                            + t * t * t * p[1],
                    ];
                    add(previous, q);
                    previous = q;
                }
                current = p;
            }
            OutlineElement::Close => {
                add(current, start);
                current = start;
                open = false;
            }
        }
    }
    if open {
        add(current, start);
    }
    winding
}

/// `isPointInPath`: the point (in the path's coordinate space) is inside under the fill rule.
pub fn path_contains(elements: &[OutlineElement], even_odd: bool, x: f32, y: f32) -> bool {
    let winding = winding_at(elements, x, y);
    if even_odd { winding % 2 != 0 } else { winding != 0 }
}

/// `isPointInStroke`: the point (in the path's coordinate space) is inside the stroke outline
/// produced by the same stroker that draws strokes.
pub fn stroke_contains(elements: &[OutlineElement], style: &StrokeStyle, x: f32, y: f32) -> bool {
    let Some(path) = build_path(elements) else {
        return false;
    };
    if !(style.width > 0.0) || !style.width.is_finite() {
        return false;
    }
    let mut stroke = style.to_rasterizer();
    let path = match stroke.dash.take() {
        Some(dash) => match path.dash(&dash, 1.0) {
            Some(path) => path,
            None => return false,
        },
        None => path,
    };
    path.stroke(&stroke, 1.0)
        .is_some_and(|outline| winding_at(&path_elements(&outline), x, y) != 0)
}

/// Writes `ImageData` pixels: straight RGBA rounded through premultiplied storage.
pub fn quantize_image_data(pixels: &mut [u8]) {
    crate::premul::quantize_premultiplied_in_place(pixels);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Vec<OutlineElement> {
        vec![
            OutlineElement::MoveTo([x, y]),
            OutlineElement::LineTo([x + w, y]),
            OutlineElement::LineTo([x + w, y + h]),
            OutlineElement::LineTo([x, y + h]),
            OutlineElement::Close,
        ]
    }

    fn state<'a>(clips: &'a [ClipPath]) -> DrawState<'a> {
        DrawState {
            op: CompositeOp::SourceOver,
            global_alpha: 1.0,
            shadow: None,
            clips,
            filter: None,
            filter_outset: 0.0,
            smoothing: ImageSmoothing::Low,
        }
    }

    const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

    #[test]
    fn pixel_aligned_fill_is_opaque_inside_and_untouched_outside() {
        let mut pixels = vec![0u8; 4 * 4 * 4];
        let mut surface = Surface {
            pixels: &mut pixels,
            width: 4,
            height: 4,
            opaque: false,
        };
        fill_path(
            &mut surface,
            &mut state(&[]),
            &rect(1.0, 1.0, 2.0, 2.0),
            false,
            IDENTITY,
            &Brush::Solid([1.0, 0.0, 0.0, 1.0]),
        );
        assert_eq!(&pixels[(4 + 1) * 4..(4 + 1) * 4 + 4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn even_odd_clip_cuts_a_hole() {
        let mut pixels = vec![0u8; 6 * 6 * 4];
        let mut surface = Surface {
            pixels: &mut pixels,
            width: 6,
            height: 6,
            opaque: false,
        };
        let mut elements = rect(0.0, 0.0, 6.0, 6.0);
        elements.extend(rect(2.0, 2.0, 2.0, 2.0));
        let clips = [ClipPath {
            elements,
            transform: IDENTITY,
            even_odd: true,
        }];
        fill_path(
            &mut surface,
            &mut state(&clips),
            &rect(0.0, 0.0, 6.0, 6.0),
            false,
            IDENTITY,
            &Brush::Solid([0.0, 0.0, 1.0, 1.0]),
        );
        let at = |x: usize, y: usize| &pixels[(y * 6 + x) * 4..(y * 6 + x) * 4 + 4];
        assert_eq!(at(0, 0), &[0, 0, 255, 255]);
        assert_eq!(at(2, 2), &[0, 0, 0, 0]);
    }

    #[test]
    fn copy_clears_outside_the_shape() {
        let mut pixels = vec![255u8; 3 * 1 * 4];
        let mut surface = Surface {
            pixels: &mut pixels,
            width: 3,
            height: 1,
            opaque: false,
        };
        let mut s = state(&[]);
        s.op = CompositeOp::Copy;
        fill_path(
            &mut surface,
            &mut s,
            &rect(0.0, 0.0, 1.0, 1.0),
            false,
            IDENTITY,
            &Brush::Solid([0.0, 1.0, 0.0, 1.0]),
        );
        assert_eq!(&pixels[0..4], &[0, 255, 0, 255]);
        assert_eq!(&pixels[4..8], &[0, 0, 0, 0]);
    }
}
