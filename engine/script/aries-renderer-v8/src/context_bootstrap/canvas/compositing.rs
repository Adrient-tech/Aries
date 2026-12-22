//! Reads the drawing state of a Canvas 2D context (composite operation, alpha, shadow,
//! `filter`, clip, smoothing and the fill/stroke brush) and runs the aries-canvas pipeline.
//!
//! `filter` functions run through the engine's CSS/SVG filter implementation: the layer is
//! wrapped in one filtered paint layer per function and rasterized with the same code that
//! paints `filter:` on elements. `url(#id)` resolves the SVG `<filter>` element through the
//! canvas element's document, exactly like a CSS `filter: url(#id)` reference.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use aries_canvas::{
    Brush, ClipPath, CompositeOp, DrawState, FilterFn, ImageSmoothing, PatternBrush, Shadow,
    Surface, Texture,
};
use aries_layout::{
    LayoutPoint, PaintBlendMode, PaintColor, PaintCompositeMode, PaintFilter, PaintFragment,
    PaintImage, PaintImageSampling, PaintRect, PaintShape, PaintSnapshot, PaintTransform2D,
    PaintViewport,
};

use super::backing_store::canvas_like_dimensions;
use super::color::{CanvasColorStyle, canvas_srgb_components};
use super::context2d::{context_bool_slot, context_number_slot, context_string_slot};
use super::state::{canvas_clip_regions, canvas_color, canvas_effects, canvas_path_state};
use super::*;
use crate::util::{get_private_value, set_private_value};
use crate::web_api_interfaces;

pub(super) const FILL_BRUSH_SLOT: &str = "__ariesCanvasFillBrush";
pub(super) const STROKE_BRUSH_SLOT: &str = "__ariesCanvasStrokeBrush";
const PATTERN_PIXELS_SLOT: &str = "__ariesCanvasPatternPixels";
const PATTERN_WIDTH_SLOT: &str = "__ariesCanvasPatternWidth";
const PATTERN_HEIGHT_SLOT: &str = "__ariesCanvasPatternHeight";
const PATTERN_REPEAT_SLOT: &str = "__ariesCanvasPatternRepeat";
const PATTERN_MATRIX_SLOT: &str = "__ariesCanvasPatternMatrix";
const PATTERN_CLEAN_SLOT: &str = "__ariesCanvasPatternOriginClean";

/// Everything a draw needs from the context, read before the pixels are borrowed (reading it
/// can run script; the pixel closure must not).
pub(super) struct DrawParams {
    pub op: CompositeOp,
    pub global_alpha: f32,
    pub shadow: Option<Shadow>,
    pub clips: Vec<ClipPath>,
    pub filters: Vec<PaintFilter>,
    pub filter_outset: f32,
    pub smoothing: ImageSmoothing,
    pub brush: Brush,
    /// False when the brush is a pattern made from a cross-origin image.
    pub origin_clean: bool,
    /// The current transform `[a, b, c, d, e, f]`.
    pub ctm: [f64; 6],
    /// The context was created with `alpha: false`.
    pub opaque: bool,
    /// The context was created with `colorSpace: "display-p3"`: sRGB inputs are converted.
    pub display_p3: bool,
}

impl DrawParams {
    pub(super) fn read<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        context: v8::Local<'s, v8::Object>,
        canvas: v8::Local<'s, v8::Object>,
        style: CanvasColorStyle,
    ) -> Self {
        let op = context_string_slot(
            scope,
            context,
            CANVAS_CONTEXT_GLOBAL_COMPOSITE_OPERATION_SLOT,
        )
        .and_then(|value| CompositeOp::parse(&value))
        .unwrap_or_default();
        let effects = canvas_effects(scope, context);
        let shadow = Shadow {
            color: effects.shadow_color,
            blur: effects.shadow_blur,
            offset_x: effects.shadow_offset_x,
            offset_y: effects.shadow_offset_y,
        };
        let global_alpha = context_number_slot(scope, context, CANVAS_CONTEXT_GLOBAL_ALPHA_SLOT)
            .unwrap_or(DEFAULT_GLOBAL_ALPHA) as f32;
        let (filters, filter_outset) = resolve_filters(scope, canvas, &effects.filter);
        let (brush, origin_clean) = context_brush(scope, context, style);
        let display_p3 = super::context2d::context_is_display_p3(scope, context);
        let brush = if display_p3 { brush_to_display_p3(brush) } else { brush };
        let mut shadow = shadow;
        if display_p3 {
            let color = shadow.color.map(|v| f32::from(v) / 255.0);
            shadow.color = aries_canvas::color_to_rgba8(aries_canvas::color_to_display_p3(color));
        }
        Self {
            op,
            global_alpha,
            shadow: shadow.is_visible().then_some(shadow),
            clips: canvas_clip_regions(scope, context),
            filters,
            filter_outset,
            smoothing: context_smoothing(scope, context),
            brush,
            origin_clean,
            ctm: canvas_path_state(scope, context).borrow().transform().coefficients,
            opaque: super::context2d::context_is_opaque(scope, context),
            display_p3,
        }
    }

    /// Runs `draw` on the canvas pixels with the drawing state.
    pub(super) fn draw(
        &self,
        pixels: &mut [u8],
        width: u32,
        height: u32,
        draw: impl FnOnce(&mut Surface<'_>, &mut DrawState<'_>, &Brush),
    ) {
        let filters = &self.filters;
        let mut runner = |layer: &mut aries_canvas::tiny_skia::Pixmap, x: i32, y: i32| {
            run_paint_filters(filters, layer, x, y);
        };
        let mut state = DrawState {
            op: self.op,
            global_alpha: self.global_alpha,
            shadow: self.shadow,
            clips: &self.clips,
            filter: (!filters.is_empty()).then_some(&mut runner as aries_canvas::FilterRunner<'_>),
            filter_outset: self.filter_outset,
            smoothing: self.smoothing,
        };
        let mut surface = Surface {
            pixels,
            width,
            height,
            opaque: self.opaque,
        };
        draw(&mut surface, &mut state, &self.brush);
    }
}

pub(super) fn context_smoothing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
) -> ImageSmoothing {
    if !context_bool_slot(scope, context, CANVAS_CONTEXT_IMAGE_SMOOTHING_ENABLED_SLOT)
        .unwrap_or(true)
    {
        return ImageSmoothing::Off;
    }
    match context_string_slot(scope, context, CANVAS_CONTEXT_IMAGE_SMOOTHING_QUALITY_SLOT)
        .as_deref()
    {
        Some("medium") => ImageSmoothing::Medium,
        Some("high") => ImageSmoothing::High,
        _ => ImageSmoothing::Low,
    }
}

/// Converts a brush's sRGB colors (solid color, gradient stops, pattern image) to Display P3.
fn brush_to_display_p3(brush: Brush) -> Brush {
    let stops = |stops: Vec<aries_canvas::ColorStop>| {
        stops
            .into_iter()
            .map(|stop| aries_canvas::ColorStop {
                offset: stop.offset,
                color: aries_canvas::color_to_display_p3(stop.color),
            })
            .collect()
    };
    match brush {
        Brush::Solid(color) => Brush::Solid(aries_canvas::color_to_display_p3(color)),
        Brush::Linear {
            x0,
            y0,
            x1,
            y1,
            stops: s,
        } => Brush::Linear {
            x0,
            y0,
            x1,
            y1,
            stops: stops(s),
        },
        Brush::Radial {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
            stops: s,
        } => Brush::Radial {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
            stops: stops(s),
        },
        Brush::Conic {
            angle,
            x,
            y,
            stops: s,
        } => Brush::Conic {
            angle,
            x,
            y,
            stops: stops(s),
        },
        // Pattern pixels are converted when the pattern brush is built.
        pattern @ Brush::Pattern(_) => pattern,
    }
}

/// The `fillStyle` or `strokeStyle` brush and whether painting with it keeps the canvas
/// origin-clean.
pub(super) fn context_brush<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    style: CanvasColorStyle,
) -> (Brush, bool) {
    let slot = match style {
        CanvasColorStyle::Fill => FILL_BRUSH_SLOT,
        CanvasColorStyle::Stroke => STROKE_BRUSH_SLOT,
    };
    if let Some(object) = get_private_value(scope, context, slot)
        .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
    {
        if let Some(brush) = aries_webapi::canvas_gradient::gradient_brush(scope, object) {
            return (brush, true);
        }
        let display_p3 = super::context2d::context_is_display_p3(scope, context);
        if let Some(brush) = pattern_brush(scope, object, display_p3) {
            let clean = get_private_value(scope, object, PATTERN_CLEAN_SLOT)
                .is_none_or(|value| value.boolean_value(scope));
            return (brush, clean);
        }
    }
    (
        Brush::Solid(canvas_srgb_components(canvas_color(scope, context, style))),
        true,
    )
}

// ---- filters ---------------------------------------------------------------------------------

/// Converts the parsed `filter` list into engine filters, resolving `url()` references.
/// Returns the filters and how far they can paint outside the source.
fn resolve_filters<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    canvas: v8::Local<'s, v8::Object>,
    list: &[FilterFn],
) -> (Vec<PaintFilter>, f32) {
    let mut filters = Vec::new();
    let mut outset = 0.0_f32;
    for function in list {
        match function {
            FilterFn::Blur(sigma) => {
                filters.push(PaintFilter::Blur(*sigma));
                outset += sigma * 3.0;
            }
            FilterFn::Brightness(v) => filters.push(PaintFilter::Brightness(*v)),
            FilterFn::Contrast(v) => filters.push(PaintFilter::Contrast(*v)),
            FilterFn::Grayscale(v) => filters.push(PaintFilter::Grayscale(*v)),
            FilterFn::HueRotate(v) => filters.push(PaintFilter::HueRotate(*v)),
            FilterFn::Invert(v) => filters.push(PaintFilter::Invert(*v)),
            FilterFn::Opacity(v) => filters.push(PaintFilter::Opacity(*v)),
            FilterFn::Saturate(v) => filters.push(PaintFilter::Saturate(*v)),
            FilterFn::Sepia(v) => filters.push(PaintFilter::Sepia(*v)),
            FilterFn::DropShadow {
                offset_x,
                offset_y,
                blur,
                color,
            } => {
                filters.push(PaintFilter::DropShadow {
                    offset: LayoutPoint::new(*offset_x, *offset_y),
                    blur_radius: *blur,
                    color: PaintColor::new(color[0], color[1], color[2], color[3]),
                });
                outset += blur * 3.0 + offset_x.abs().max(offset_y.abs());
            }
            FilterFn::Url(raw) => {
                // A reference that does not resolve makes the whole filter a no-op, as CSS does
                // for a missing filter element.
                let Some(resolved) = resolve_url_filter(scope, canvas, raw) else {
                    return (Vec::new(), 0.0);
                };
                filters.extend(resolved);
                outset = f32::INFINITY;
            }
        }
    }
    (filters, outset)
}

/// Resolves `url(#id)` to the SVG filter graph of the referenced `<filter>` element in the
/// canvas element's document. OffscreenCanvas has no document, so references do not resolve.
fn resolve_url_filter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    canvas: v8::Local<'s, v8::Object>,
    raw: &str,
) -> Option<Vec<PaintFilter>> {
    if !web_api_interfaces::HTMLCanvasElement::is_instance(scope, canvas) {
        return None;
    }
    let (width, height) = canvas_like_dimensions(scope, canvas)?;
    let (runtime_ptr, handle) =
        crate::native_bridge::node_runtime_and_handle_from_object(scope, canvas).ok()?;
    let runtime = unsafe { &*runtime_ptr };
    let reads = RefCell::new(crate::native_bridge::element::StyleObservation::new(runtime));
    let source = crate::layout_renderer::PageSvgLayoutSource::new(runtime, &reads);
    let bounds = aries_svg::SvgGeometryBox {
        x: 0.0,
        y: 0.0,
        width: f64::from(width),
        height: f64::from(height),
    };
    let filter = aries_layout::svg::solver::svg_reference_filter(
        &source,
        handle,
        raw,
        aries_layout::svg::SvgViewport::new(f64::from(width), f64::from(height)),
        bounds,
    )?;
    Some(filter.effects.to_vec())
}

/// Applies `filters` (first function first) to a premultiplied layer whose top-left pixel is
/// canvas pixel `(origin_x, origin_y)`, through the engine's paint pipeline.
fn run_paint_filters(
    filters: &[PaintFilter],
    layer: &mut aries_canvas::tiny_skia::Pixmap,
    origin_x: i32,
    origin_y: i32,
) {
    let (width, height) = (layer.width(), layer.height());
    let mut straight = layer.data().to_vec();
    aries_canvas::unpremultiply_buffer(&mut straight);
    let Ok(image) = aries_image::RgbaImage::try_new(width, height, straight) else {
        return;
    };
    let mut snapshot = PaintSnapshot::new(
        PaintViewport::new(width, height, 1.0),
        PaintColor::new(0.0, 0.0, 0.0, 0.0),
    );
    let image = snapshot.add_image(Arc::new(image));
    // Fragments use canvas coordinates; the transform moves them onto the layer.
    let transform = PaintTransform2D::new([
        1.0,
        0.0,
        0.0,
        1.0,
        -f64::from(origin_x),
        -f64::from(origin_y),
    ]);
    let area = PaintRect::new(origin_x as f32, origin_y as f32, width as f32, height as f32);
    // The first filter function is innermost.
    for filter in filters.iter().rev() {
        snapshot.push_fragment(PaintFragment::PushLayer {
            opacity: 1.0,
            blend_mode: PaintBlendMode::Normal,
            composite: PaintCompositeMode::SrcOver,
            clip: PaintShape::Rect(area),
            transform,
            filter: Some(filter.clone()),
        });
    }
    snapshot.push_fragment(PaintFragment::Image(PaintImage {
        image,
        destination: area,
        sampling: PaintImageSampling::Nearest,
        transform,
    }));
    for _ in filters {
        snapshot.push_fragment(PaintFragment::PopLayer);
    }
    if let Ok(raster) = aries_paint::raster_snapshot_premultiplied(&snapshot)
        && raster.width == width
        && raster.height == height
        && raster.rgba.len() == layer.data().len()
    {
        layer.data_mut().copy_from_slice(&raster.rgba);
    }
}

// ---- patterns --------------------------------------------------------------------------------

/// Builds the object returned by `createPattern`.
pub(super) fn build_pattern_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    repetition: &str,
    origin_clean: bool,
) -> v8::Local<'s, v8::Object> {
    let pattern = v8::Object::new(scope);
    if let Some(prototype) = crate::util::global_constructor_prototype(scope, "CanvasPattern") {
        let _ = pattern.set_prototype(scope, prototype.into());
    }
    let _ = web_api_interfaces::CanvasPattern::DESCRIPTOR.initialize(scope, pattern);
    let store = v8::ArrayBuffer::new_backing_store_from_vec(pixels).make_shared();
    let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);
    set_private_value(scope, pattern, PATTERN_PIXELS_SLOT, buffer.into());
    let w = v8::Number::new(scope, f64::from(width));
    let h = v8::Number::new(scope, f64::from(height));
    set_private_value(scope, pattern, PATTERN_WIDTH_SLOT, w.into());
    set_private_value(scope, pattern, PATTERN_HEIGHT_SLOT, h.into());
    if let Some(repetition) = v8::String::new(scope, repetition) {
        set_private_value(scope, pattern, PATTERN_REPEAT_SLOT, repetition.into());
    }
    let clean = v8::Boolean::new(scope, origin_clean);
    set_private_value(scope, pattern, PATTERN_CLEAN_SLOT, clean.into());
    set_pattern_matrix(scope, pattern, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    pattern
}

/// `CanvasPattern.setTransform(matrix)`.
pub(super) fn set_pattern_matrix<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pattern: v8::Local<'s, v8::Object>,
    matrix: [f64; 6],
) {
    let array = v8::Array::new(scope, 6);
    for (index, value) in matrix.iter().enumerate() {
        let value = v8::Number::new(scope, *value);
        let _ = array.set_index(scope, index as u32, value.into());
    }
    set_private_value(scope, pattern, PATTERN_MATRIX_SLOT, array.into());
}

pub(super) fn is_pattern_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
) -> bool {
    get_private_value(scope, object, PATTERN_PIXELS_SLOT).is_some()
}

fn pattern_brush<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pattern: v8::Local<'s, v8::Object>,
    display_p3: bool,
) -> Option<Brush> {
    let buffer = v8::Local::<v8::ArrayBuffer>::try_from(get_private_value(
        scope,
        pattern,
        PATTERN_PIXELS_SLOT,
    )?)
    .ok()?;
    let mut pixels: Vec<u8> = buffer.get_backing_store().iter().map(Cell::get).collect();
    if display_p3 {
        aries_canvas::convert_rgba8_srgb_to_display_p3(&mut pixels);
    }
    let width = context_number_slot(scope, pattern, PATTERN_WIDTH_SLOT)? as u32;
    let height = context_number_slot(scope, pattern, PATTERN_HEIGHT_SLOT)? as u32;
    let repeat = context_string_slot(scope, pattern, PATTERN_REPEAT_SLOT).unwrap_or_default();
    let matrix = v8::Local::<v8::Array>::try_from(get_private_value(
        scope,
        pattern,
        PATTERN_MATRIX_SLOT,
    )?)
    .ok()?;
    let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for (index, slot) in m.iter_mut().enumerate() {
        *slot = matrix
            .get_index(scope, index as u32)
            .and_then(|value| value.number_value(scope))
            .unwrap_or(*slot);
    }
    let texture = Texture::from_straight(&pixels, width, height)?;
    Some(Brush::Pattern(PatternBrush {
        texture: Rc::new(RefCell::new(texture)),
        repeat_x: matches!(repeat.as_str(), "" | "repeat" | "repeat-x"),
        repeat_y: matches!(repeat.as_str(), "" | "repeat" | "repeat-y"),
        matrix: m,
    }))
}

/// True when `value` is a gradient or pattern created by canvas code.
pub(super) fn is_brush_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Option<v8::Local<'s, v8::Object>> {
    let object = v8::Local::<v8::Object>::try_from(value).ok()?;
    (aries_webapi::canvas_gradient::is_gradient(scope, object) || is_pattern_object(scope, object))
        .then_some(object)
}
