//! `CanvasGradient`: geometry from `createLinearGradient` / `createRadialGradient` /
//! `createConicGradient`, color stops from `addColorStop`, and the paint brush they describe.

use crate::interfaces as web_api_interfaces;
use aries_v8_util::{get_private_value, global_constructor_prototype, set_private_value};
use aries_webapi_declare::WebApiFunctionTemplate;
use aries_webidl as webidl;

const GRADIENT_KIND_SLOT: &str = "__ariesCanvasGradientKind";
const GRADIENT_GEOMETRY_SLOT: &str = "__ariesCanvasGradientGeometry";
/// Flat list of `[offset, r, g, b, a]` stops (straight sRGB in 0..=1), sorted by offset.
const GRADIENT_STOPS_SLOT: &str = "__ariesCanvasGradientStops";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GradientKind {
    Linear,
    Radial,
    Conic,
}

impl GradientKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::Radial => "radial",
            Self::Conic => "conic",
        }
    }
}

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::CanvasGradient, enumerable)]
struct CanvasGradientTemplateMethodsDeclaration {
    #[webapi(
        method = "addColorStop",
        length = 2,
        callback = canvas_gradient_add_color_stop_callback
    )]
    add_color_stop: (),
}

#[derive(webidl::WebIdlArgs)]
#[webidl(prefix = "CanvasGradient.addColorStop")]
struct CanvasGradientAddColorStopArgs {
    #[webidl(required)]
    offset: f64,
    #[webidl(required)]
    color: String,
}

fn number_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    slot: &str,
) -> Option<Vec<f64>> {
    let array = v8::Local::<v8::Array>::try_from(get_private_value(scope, object, slot)?).ok()?;
    (0..array.length())
        .map(|index| array.get_index(scope, index)?.number_value(scope))
        .collect()
}

fn set_number_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    slot: &str,
    values: &[f64],
) {
    let array = v8::Array::new(scope, values.len() as i32);
    for (index, value) in values.iter().enumerate() {
        let value = v8::Number::new(scope, *value);
        let _ = array.set_index(scope, index as u32, value.into());
    }
    set_private_value(scope, object, slot, array.into());
}

/// `addColorStop(offset, color)`: offsets outside 0..=1 throw `IndexSizeError`, unparsable
/// colors throw `SyntaxError`; a stop with an offset equal to existing stops goes after them.
pub fn canvas_gradient_add_color_stop_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some(parsed) = webidl::parse_args::<CanvasGradientAddColorStopArgs>(scope, &args) else {
        return;
    };
    if !(0.0..=1.0).contains(&parsed.offset) {
        webidl::throw_index_size_error(scope);
        return;
    }
    let Some([r, g, b, a]) = aries_canvas::parse_css_color_rgba(&parsed.color) else {
        webidl::throw_dom_exception(
            scope,
            "SyntaxError",
            "CanvasGradient.addColorStop: the color could not be parsed.",
        );
        return;
    };
    let gradient = args.this();
    let mut stops = number_array(scope, gradient, GRADIENT_STOPS_SLOT).unwrap_or_default();
    let at = stops
        .chunks_exact(5)
        .position(|stop| stop[0] > parsed.offset)
        .map_or(stops.len(), |index| index * 5);
    stops.splice(
        at..at,
        [
            parsed.offset,
            f64::from(r),
            f64::from(g),
            f64::from(b),
            f64::from(a),
        ],
    );
    set_number_array(scope, gradient, GRADIENT_STOPS_SLOT, &stops);
    rv.set_undefined();
}

/// A gradient object with no geometry (kept for callers that only need the brand).
pub fn build<'s>(scope: &mut v8::PinScope<'s, '_>) -> v8::Local<'s, v8::Object> {
    let gradient = v8::Object::new(scope);
    if let Some(prototype) = global_constructor_prototype(scope, "CanvasGradient") {
        let _ = gradient.set_prototype(scope, prototype.into());
    }
    web_api_interfaces::CanvasGradient::DESCRIPTOR
        .initialize(scope, gradient)
        .expect("CanvasGradient must accept its native brand");
    gradient
}

/// A gradient with geometry: linear `[x0, y0, x1, y1]`, radial `[x0, y0, r0, x1, y1, r1]`,
/// conic `[startAngle, x, y]`.
pub fn build_with_geometry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    kind: GradientKind,
    geometry: &[f64],
) -> v8::Local<'s, v8::Object> {
    let gradient = build(scope);
    let kind = v8::String::new(scope, kind.as_str()).expect("short ASCII string");
    set_private_value(scope, gradient, GRADIENT_KIND_SLOT, kind.into());
    set_number_array(scope, gradient, GRADIENT_GEOMETRY_SLOT, geometry);
    set_number_array(scope, gradient, GRADIENT_STOPS_SLOT, &[]);
    gradient
}

/// The paint brush a gradient object describes, or `None` for objects that are not gradients.
pub fn gradient_brush<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
) -> Option<aries_canvas::Brush> {
    let kind = get_private_value(scope, object, GRADIENT_KIND_SLOT)?.to_rust_string_lossy(scope);
    let geometry = number_array(scope, object, GRADIENT_GEOMETRY_SLOT)?;
    let stops: Vec<aries_canvas::ColorStop> = number_array(scope, object, GRADIENT_STOPS_SLOT)
        .unwrap_or_default()
        .chunks_exact(5)
        .map(|stop| aries_canvas::ColorStop {
            offset: stop[0] as f32,
            color: [stop[1] as f32, stop[2] as f32, stop[3] as f32, stop[4] as f32],
        })
        .collect();
    Some(match (kind.as_str(), geometry.as_slice()) {
        ("linear", &[x0, y0, x1, y1]) => aries_canvas::Brush::Linear {
            x0,
            y0,
            x1,
            y1,
            stops,
        },
        ("radial", &[x0, y0, r0, x1, y1, r1]) => aries_canvas::Brush::Radial {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
            stops,
        },
        ("conic", &[angle, x, y]) => aries_canvas::Brush::Conic { angle, x, y, stops },
        _ => return None,
    })
}

/// True when `object` is a gradient created with geometry.
pub fn is_gradient<'s>(scope: &mut v8::PinScope<'s, '_>, object: v8::Local<'s, v8::Object>) -> bool {
    get_private_value(scope, object, GRADIENT_KIND_SLOT).is_some()
}

pub fn install<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
) {
    CanvasGradientTemplateMethodsDeclaration::initialize_prototype_template(
        scope,
        template.prototype_template(scope),
    );
}
