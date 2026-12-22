//! Web Animations runtime for a window realm.
//!
//! The playback model (Animation, KeyframeEffect, timelines, interpolation, composite,
//! getAnimations) is the JavaScript in `js/`, installed once per realm. Rust supplies what
//! JavaScript cannot reach: the style engine's running CSS animations and transitions
//! (`cssSnapshots`), control of them (`cssControl`) and driving them from a scroll or view
//! timeline (`cssDrive`).

use super::*;
use crate::style_engine::CssAnimationControl;

const API_SLOT: &str = "__ariesWebAnimationsApi";

/// The JavaScript parts, joined in order into one function expression.
const PARTS: [&str; 10] = [
    include_str!("js/00_head.js"),
    include_str!("js/01_colors.js"),
    include_str!("js/10_easing.js"),
    include_str!("js/20_values.js"),
    include_str!("js/30_timing_keyframes.js"),
    include_str!("js/40_effects.js"),
    include_str!("js/50_timelines.js"),
    include_str!("js/60_animation.js"),
    include_str!("js/70_apply.js"),
    include_str!("js/80_css.js"),
];
const TAIL: &str = include_str!("js/90_install.js");

/// Returns the realm's Web Animations API object (`animate`, `getAnimations`,
/// `documentGetAnimations`, `Animation`, `KeyframeEffect`), installing the runtime on first
/// use. `None` when it could not be installed; callers then keep the native fallback.
pub(super) fn prelude_api<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    if let Some(value) = get_private_value(scope, global, API_SLOT) {
        // `false` marks a failed install so it is not retried on every call.
        return v8::Local::<v8::Object>::try_from(value).ok();
    }
    let failed = v8::Boolean::new(scope, false);
    set_private_value(scope, global, API_SLOT, failed.into());
    let api = install(scope, global)?;
    set_private_value(scope, global, API_SLOT, api.into());
    Some(api)
}

macro_rules! native_function {
    ($scope:expr, $object:expr, $name:expr, $callback:path) => {{
        if let Some(function) = v8::Function::builder($callback).build($scope) {
            let key = v8str($scope, $name);
            let _ = $object.set($scope, key.into(), function.into());
        }
    }};
}

fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'s, v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    let mut source = String::new();
    for part in PARTS {
        source.push_str(part);
        source.push('\n');
    }
    source.push_str(TAIL);
    let script = aries_v8_init::code_cache::compile_bootstrap(scope, "animations", &source)?;
    let factory = crate::script_execution::execute_compiled_script(scope, script)?;
    let factory = v8::Local::<v8::Function>::try_from(factory).ok()?;
    let natives = v8::Object::new(scope);
    native_function!(scope, natives, "cssSnapshots", css_snapshots_callback);
    native_function!(scope, natives, "cssControl", css_control_callback);
    native_function!(scope, natives, "cssDrive", css_drive_callback);
    let api = factory.call(scope, global.into(), &[natives.into(), global.into()])?;
    v8::Local::<v8::Object>::try_from(api).ok()
}

/// The runtime's `compositorSamples()` result, when the runtime is installed in this realm.
/// It is never installed just for this: a realm without Web Animations has none to sample.
pub(super) fn compositor_samples<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Array>> {
    let global = scope.get_current_context().global(scope);
    let api = get_private_value(scope, global, API_SLOT)
        .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())?;
    let key = v8::String::new(scope, "compositorSamples")?;
    let function = api
        .get(scope, key.into())
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())?;
    let result = function.call(scope, api.into(), &[])?;
    v8::Local::<v8::Array>::try_from(result).ok()
}

/// Calls `api[member]` with the native call's receiver and arguments. Returns true when the
/// runtime handled the call (including when the script threw).
pub(super) fn forward_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    api: v8::Local<'s, v8::Object>,
    member: &str,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Some(key) = v8::String::new(scope, member) else {
        return false;
    };
    let Some(function) = api
        .get(scope, key.into())
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
    else {
        return false;
    };
    let values = (0..args.length()).map(|index| args.get(index)).collect::<Vec<_>>();
    if let Some(result) = function.call(scope, args.this().into(), &values) {
        rv.set(result);
    }
    true
}

/// `new api[member](...args)` for the native constructors.
pub(super) fn forward_construct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    api: v8::Local<'s, v8::Object>,
    member: &str,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Some(key) = v8::String::new(scope, member) else {
        return false;
    };
    let Some(constructor) = api
        .get(scope, key.into())
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
    else {
        return false;
    };
    let values = (0..args.length()).map(|index| args.get(index)).collect::<Vec<_>>();
    if let Some(instance) = constructor.new_instance(scope, &values) {
        rv.set(instance.into());
    }
    true
}

fn set_property<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
    value: v8::Local<'s, v8::Value>,
) {
    let Some(key) = v8::String::new(scope, name) else {
        return;
    };
    let _ = object.set(scope, key.into(), value);
}

fn string_arg(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    index: i32,
) -> String {
    args.get(index).to_rust_string_lossy(scope)
}

/// `cssSnapshots(elementOrDocument)`: running CSS animations and transitions of the element,
/// or of the whole document, as plain objects.
fn css_snapshots_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let empty = v8::Array::new(scope, 0);
    let Ok(root) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(empty.into());
        return;
    };
    let Ok((host_ptr, handle)) = node_runtime_and_handle_from_object(scope, root) else {
        rv.set(empty.into());
        return;
    };
    let snapshots = {
        let runtime = unsafe { &*host_ptr };
        let is_element = runtime
            .dom_host()
            .node(handle)
            .is_some_and(|node| node.as_element().is_some());
        let document = if is_element {
            None
        } else {
            Some(handle)
        };
        runtime
            .css_animation_snapshots()
            .into_iter()
            .filter(|snapshot| {
                if is_element {
                    snapshot.target == handle
                } else {
                    runtime.dom_host().owner_document_handle(snapshot.target) == document
                }
            })
            .collect::<Vec<_>>()
    };
    let mut values: Vec<v8::Local<'s, v8::Value>> = Vec::with_capacity(snapshots.len());
    for snapshot in snapshots {
        let Some(element) = unsafe { &mut *host_ptr }
            .native_bridge_mut()
            .wrap_handle(scope, host_ptr, snapshot.target)
        else {
            continue;
        };
        let object = v8::Object::new(scope);
        set_property(scope, object, "element", element.into());
        let kind = v8str(scope, if snapshot.is_transition { "transition" } else { "animation" });
        set_property(scope, object, "kind", kind.into());
        let name = v8::String::new(scope, &snapshot.name).unwrap_or_else(|| v8str(scope, ""));
        set_property(scope, object, "name", name.into());
        let state = v8str(scope, snapshot.state);
        set_property(scope, object, "state", state.into());
        let direction = v8str(scope, snapshot.direction);
        set_property(scope, object, "direction", direction.into());
        let fill = v8str(scope, snapshot.fill);
        set_property(scope, object, "fill", fill.into());
        for (key, number) in [
            ("currentMs", snapshot.current_ms),
            ("durationMs", snapshot.duration_ms),
            ("delayMs", snapshot.delay_ms),
            ("iterations", snapshot.iterations),
        ] {
            let number = v8::Number::new(scope, number);
            set_property(scope, object, key, number.into());
        }
        values.push(object.into());
    }
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}

/// `cssControl(element, kind, name, op, arg)` -> boolean.
fn css_control_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Ok(element) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let Ok((host_ptr, handle)) = node_runtime_and_handle_from_object(scope, element) else {
        rv.set_bool(false);
        return;
    };
    let is_transition = string_arg(scope, &args, 1) == "transition";
    let name = string_arg(scope, &args, 2);
    let operation = string_arg(scope, &args, 3);
    let amount = args.get(4).number_value(scope).unwrap_or(0.0);
    let control = match operation.as_str() {
        "pause" => CssAnimationControl::Pause,
        "play" => CssAnimationControl::Play,
        "cancel" => CssAnimationControl::Cancel,
        "finish" => CssAnimationControl::Finish,
        "seek" => CssAnimationControl::Seek(amount),
        _ => {
            rv.set_bool(false);
            return;
        }
    };
    let applied = unsafe { &*host_ptr }.control_css_animation(handle, is_transition, &name, control);
    rv.set_bool(applied);
}

/// `cssDrive(element, name, totalIterations)`: hold the animation at that progress.
fn css_drive_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Ok(element) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let Ok((host_ptr, handle)) = node_runtime_and_handle_from_object(scope, element) else {
        rv.set_bool(false);
        return;
    };
    let name = string_arg(scope, &args, 1);
    let total = args.get(2).number_value(scope).unwrap_or(0.0);
    let changed = unsafe { &*host_ptr }.drive_css_animation(handle, &name, total);
    rv.set_bool(changed);
}
