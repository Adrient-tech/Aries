//! `CanvasPattern.setTransform(transform)`.

use aries_webapi::canvas_context_values::transform::transform_init_coefficients;
use aries_webapi::geometry::DomMatrix2DInit;
use aries_webapi_declare::WebApiFunctionTemplate;

use super::compositing::{is_pattern_object, set_pattern_matrix};
use crate::{util::throw_type_error, web_api_interfaces, webidl};

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::CanvasPattern, enumerable)]
struct CanvasPatternMethods {
    #[webapi(
        method = "setTransform",
        length = 0,
        callback = canvas_pattern_set_transform_callback
    )]
    set_transform: (),
}

pub(super) fn install_canvas_pattern_template_bindings<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
) {
    let prototype = template.prototype_template(scope);
    CanvasPatternMethods::initialize_prototype_template(scope, prototype);
}

fn canvas_pattern_set_transform_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let pattern = args.this();
    if !is_pattern_object(scope, pattern) {
        throw_type_error(
            scope,
            "CanvasPattern.setTransform called on incompatible receiver.",
        );
        return;
    }
    let init = match webidl::parse_dictionary::<DomMatrix2DInit>(
        scope,
        args.get(0),
        webidl::Context::argument("CanvasPattern.setTransform", 1),
    ) {
        Ok(init) => init.unwrap_or_default(),
        Err(error) => {
            webidl::throw_error(scope, &error);
            return;
        }
    };
    let Some(matrix) = transform_init_coefficients(scope, &init) else {
        return;
    };
    // A matrix with non-finite entries leaves the pattern transform unchanged.
    if matrix.iter().all(|value| value.is_finite()) {
        set_pattern_matrix(scope, pattern, matrix);
    }
    rv.set_undefined();
}
