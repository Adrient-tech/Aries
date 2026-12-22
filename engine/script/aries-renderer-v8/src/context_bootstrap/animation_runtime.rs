use super::*;
use crate::web_api_interfaces;
pub(super) use aries_webapi::animation::{
    ANIMATION_EFFECT_SLOT, ANIMATION_FINISH_TOKEN_SLOT, ANIMATION_FINISHED_RESOLVE_SLOT,
    ANIMATION_PLAY_STATE_SLOT, ANIMATION_START_TIME_SLOT, ANIMATION_TIMELINE_SLOT,
    KEYFRAME_EFFECT_END_TIME_SLOT, KEYFRAME_EFFECT_KEYFRAMES_SLOT, KEYFRAME_EFFECT_TARGET_SLOT,
    animation_effect_getter, animation_start_time_getter, require_animation_receiver,
};
use aries_webapi::events::value::construct_native_animation_playback_event;
use aries_webapi_declare::{WebApiFunctionTemplate, WebApiObject};
use aries_webidl as webidl;

use crate::native_bridge::node_runtime_and_handle_from_object;
use crate::util::{get_private_object, get_private_value, set_private_value};

mod element_registry;
mod timeline;

// The Web Animations runtime (JavaScript model plus style-engine bridges). The native code
// below stays as the fallback when the runtime cannot be installed.
#[path = "animations/mod.rs"]
mod animations;

/// One Web Animation the compositor can run, as sampled by the script runtime.
#[derive(Clone, Debug)]
pub(crate) struct CompositorWebAnimation {
    pub(crate) target: crate::document_runtime::DomHandle,
    pub(crate) seq: u64,
    pub(crate) opacity: bool,
    /// `(progress, value)`: `[a, b, c, d, e, f]` of the transform function list, or `[opacity]`.
    pub(crate) samples: Vec<(f32, Vec<f64>)>,
    pub(crate) duration: f64,
    pub(crate) delay: f64,
    pub(crate) end_delay: f64,
    pub(crate) iterations: f64,
    pub(crate) iteration_start: f64,
    pub(crate) direction: u8,
    pub(crate) fill: u8,
    pub(crate) rate: f64,
    pub(crate) current_time: f64,
    pub(crate) paused: bool,
    /// 0 replace, 1 add, 2 accumulate: how this effect combines with the ones
    /// below it when several effects animate the same property of an element.
    pub(crate) composite: u8,
    /// Position in the element's effect stack for this property (composite order).
    pub(crate) order: u32,
    /// Scroll-driven: `(scroller, vertical, start, end, scale)`; `None` scroller = the root.
    pub(crate) timeline: Option<(Option<crate::document_runtime::DomHandle>, bool, f64, f64, f64)>,
}

/// Reads `compositorSamples()` from the Web Animations runtime of the current realm.
pub(crate) fn compositor_web_animations(
    scope: &mut v8::PinScope<'_, '_>,
) -> Vec<CompositorWebAnimation> {
    let Some(list) = animations::compositor_samples(scope) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let number = |scope: &mut v8::PinScope<'_, '_>, object: v8::Local<'_, v8::Object>, name: &str| {
        let key = v8::String::new(scope, name)?;
        object.get(scope, key.into())?.number_value(scope)
    };
    for index in 0..list.length() {
        let Some(entry) = list
            .get_index(scope, index)
            .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
        else {
            continue;
        };
        let Some(target) = v8::String::new(scope, "target")
            .and_then(|key| entry.get(scope, key.into()))
            .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
        else {
            continue;
        };
        let Ok((_, handle)) = node_runtime_and_handle_from_object(scope, target) else {
            continue;
        };
        let opacity = v8::String::new(scope, "property")
            .and_then(|key| entry.get(scope, key.into()))
            .map(|value| value.to_rust_string_lossy(scope) == "opacity")
            .unwrap_or(false);
        let Some(samples) = v8::String::new(scope, "samples")
            .and_then(|key| entry.get(scope, key.into()))
            .and_then(|value| v8::Local::<v8::Array>::try_from(value).ok())
        else {
            continue;
        };
        let mut parsed = Vec::with_capacity(samples.length() as usize);
        for sample in 0..samples.length() {
            let Some(pair) = samples
                .get_index(scope, sample)
                .and_then(|value| v8::Local::<v8::Array>::try_from(value).ok())
            else {
                continue;
            };
            let Some(at) = pair.get_index(scope, 0).and_then(|value| value.number_value(scope))
            else {
                continue;
            };
            let Some(value) = pair.get_index(scope, 1) else {
                continue;
            };
            let values = if let Ok(matrix) = v8::Local::<v8::Array>::try_from(value) {
                (0..matrix.length())
                    .filter_map(|item| {
                        matrix.get_index(scope, item).and_then(|value| value.number_value(scope))
                    })
                    .collect::<Vec<f64>>()
            } else {
                value.number_value(scope).into_iter().collect()
            };
            if values.iter().all(|value| value.is_finite()) {
                parsed.push((at as f32, values));
            }
        }
        let read = |scope: &mut v8::PinScope<'_, '_>, name: &str| number(scope, entry, name);
        let timeline = v8::String::new(scope, "timeline")
            .and_then(|key| entry.get(scope, key.into()))
            .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
            .map(|timeline| {
                let scroller = v8::String::new(scope, "scroller")
                    .and_then(|key| timeline.get(scope, key.into()))
                    .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
                    .and_then(|object| node_runtime_and_handle_from_object(scope, object).ok())
                    .map(|(_, handle)| handle);
                let vertical = v8::String::new(scope, "vertical")
                    .and_then(|key| timeline.get(scope, key.into()))
                    .is_some_and(|value| value.boolean_value(scope));
                let start = number(scope, timeline, "start").unwrap_or(0.0);
                let end = number(scope, timeline, "end").unwrap_or(0.0);
                let scale = number(scope, timeline, "scale").unwrap_or(100.0);
                (scroller, vertical, start, end, scale)
            });
        let paused = v8::String::new(scope, "paused")
            .and_then(|key| entry.get(scope, key.into()))
            .is_some_and(|value| value.boolean_value(scope));
        out.push(CompositorWebAnimation {
            target: handle,
            seq: read(scope, "seq").unwrap_or(0.0) as u64,
            opacity,
            samples: parsed,
            duration: read(scope, "duration").unwrap_or(0.0),
            delay: read(scope, "delay").unwrap_or(0.0),
            end_delay: read(scope, "endDelay").unwrap_or(0.0),
            iterations: read(scope, "iterations").unwrap_or(1.0),
            iteration_start: read(scope, "iterationStart").unwrap_or(0.0),
            direction: read(scope, "direction").unwrap_or(0.0) as u8,
            fill: read(scope, "fill").unwrap_or(0.0) as u8,
            rate: read(scope, "rate").unwrap_or(1.0),
            current_time: read(scope, "currentTime").unwrap_or(0.0),
            paused,
            composite: read(scope, "composite").unwrap_or(0.0) as u8,
            order: read(scope, "order").unwrap_or(0.0) as u32,
            timeline,
        });
    }
    out
}

/// Installs the Web Animations runtime in the current window realm (idempotent). Call it once
/// the window's `document`, `Element` and `Document` exist; it is also installed lazily on
/// the first call of `Element.animate()`, `getAnimations()` or `new Animation()`.
pub(crate) fn install_web_animations(scope: &mut v8::PinScope<'_, '_>) -> bool {
    animations::prelude_api(scope).is_some()
}

/// `new KeyframeEffect(...)`: the runtime's class when installed, else the value-only native.
pub(super) fn keyframe_effect_constructor_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if args.is_construct_call()
        && let Some(api) = animations::prelude_api(scope)
        && animations::forward_construct(scope, api, "KeyframeEffect", &args, &mut rv)
    {
        return;
    }
    aries_webapi::animation::keyframe_effect_constructor_callback(scope, args, rv);
}

const ANIMATION_MICROTASK_ANIMATION_SLOT: &str = "__ariesAnimationMicrotaskAnimation";
const ANIMATION_MICROTASK_TOKEN_SLOT: &str = "__ariesAnimationMicrotaskToken";
const CSS_ANIMATION_TARGET_SLOT: &str = "__ariesCssAnimationTarget";

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::Animation, enumerable)]
struct AnimationPrototypeMethodsDeclaration {
    #[webapi(method, length = 0, callback = animation_play_callback, receiver = false)]
    play: (),
    #[webapi(method, length = 0, callback = animation_pause_callback)]
    pause: (),
    #[webapi(method, length = 0, callback = animation_cancel_callback)]
    cancel: (),
    #[webapi(method, length = 0, callback = animation_finish_callback, receiver = false)]
    finish: (),
    #[webapi(method, length = 0, callback = animation_reverse_callback)]
    reverse: (),
    #[webapi(method, length = 0, callback = animation_commit_styles_callback)]
    commit_styles: (),
}

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::Element, enumerable)]
struct ElementAnimationPrototypeDeclaration {
    #[webapi(method, length = 0, callback = element_animate_callback)]
    animate: (),
    #[webapi(method, length = 0, callback = element_get_animations_callback)]
    get_animations: (),
}

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::Document, enumerable)]
struct DocumentAnimationPrototypeDeclaration {
    #[webapi(method, length = 0, callback = document_get_animations_callback)]
    get_animations: (),
}

#[derive(WebApiObject)]
#[webapi(plain)]
struct AnimationFinishMicrotaskPayloadDeclaration<'s> {
    #[webapi(slot = ANIMATION_MICROTASK_ANIMATION_SLOT)]
    animation: v8::Local<'s, v8::Object>,
    #[webapi(slot = ANIMATION_MICROTASK_TOKEN_SLOT)]
    token: f64,
}

pub(super) fn install_animation_template_bindings<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    interface_name: &str,
) {
    aries_webapi::animation::install_value_template_bindings(scope, template, interface_name);
    let prototype = template.prototype_template(scope);
    match interface_name {
        "Animation" => {
            AnimationPrototypeMethodsDeclaration::initialize_prototype_template(scope, prototype);
        }
        "Element" => {
            ElementAnimationPrototypeDeclaration::initialize_prototype_template(scope, prototype);
        }
        "Document" => {
            timeline::DocumentTimelineAttributeDeclaration::initialize_prototype_template(
                scope, prototype,
            );
            DocumentAnimationPrototypeDeclaration::initialize_prototype_template(scope, prototype);
        }
        "AnimationTimeline" => {
            timeline::AnimationTimelinePrototypeDeclaration::initialize_prototype_template(
                scope, prototype,
            );
        }
        _ => {}
    }
}

pub(super) fn animation_constructor_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if args.is_construct_call()
        && let Some(api) = animations::prelude_api(scope)
        && animations::forward_construct(scope, api, "Animation", &args, &mut rv)
    {
        return;
    }
    let default_timeline = if args.is_construct_call() && args.get(1).is_undefined() {
        timeline::current_document_timeline(scope)
    } else {
        None
    };
    aries_webapi::animation::animation_constructor_with_default_timeline(
        scope,
        args,
        rv,
        default_timeline,
    );
}

pub(super) fn animation_effect_setter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let value = args.get(0);
    if !value.is_null_or_undefined()
        && let Err(error) = webidl::convert_with_options::<webidl::InterfaceObject>(
            scope,
            value,
            webidl::Context::member("Animation", "effect"),
            &webidl::InterfaceOptions {
                name: "AnimationEffect",
                brand_check: web_api_interfaces::AnimationEffect::is_instance,
            },
        )
    {
        webidl::throw_error(scope, &error);
        return;
    }
    set_animation_effect_value(scope, args.this(), value);
    rv.set_undefined();
}

pub(super) fn animation_start_time_setter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if !require_animation_receiver(scope, args.this(), "startTime setter") {
        return;
    }
    set_animation_start_time_value(scope, args.this(), args.get(0));
    rv.set_undefined();
}

pub(super) fn animation_play_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    animation_play(scope, args.this());
    rv.set_undefined();
}

pub(super) fn animation_pause_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    set_animation_play_state(scope, args.this(), "paused");
    bump_animation_finish_token(scope, args.this());
    rv.set_undefined();
}

pub(super) fn animation_cancel_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    clear_animation_effect_style(scope, args.this());
    element_registry::unregister(scope, args.this());
    set_animation_play_state(scope, args.this(), "idle");
    bump_animation_finish_token(scope, args.this());
    rv.set_undefined();
}

pub(super) fn animation_finish_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if animation_end_time(scope, args.this()).is_infinite() {
        aries_v8_util::throw_dom_exception(
            scope,
            "InvalidStateError",
            "An animation with an infinite end time cannot finish.",
        );
        return;
    }
    animation_finish(scope, args.this());
    rv.set_undefined();
}

pub(super) fn animation_reverse_callback(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    rv.set_undefined();
}

pub(super) fn animation_commit_styles_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if let Some(target) = get_private_object(scope, args.this(), CSS_ANIMATION_TARGET_SLOT) {
        commit_css_animation_styles(scope, target);
    } else {
        commit_animation_effect_styles(scope, args.this());
    }
    rv.set_undefined();
}

fn element_animate_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if let Some(api) = animations::prelude_api(scope)
        && animations::forward_call(scope, api, "animate", &args, &mut rv)
    {
        return;
    }
    let Some(constructor) = global_constructor_object(scope, "Animation")
        .and_then(|constructor| v8::Local::<v8::Function>::try_from(constructor).ok())
    else {
        rv.set_undefined();
        return;
    };
    let options = args.get(1);
    let effect = if args.get(0).is_null_or_undefined() && options.is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        let Some(effect) = new_keyframe_effect_for_target(scope, args.this(), args.get(0), options)
        else {
            return;
        };
        effect.into()
    };
    let timeline_option = if let Ok(options) = v8::Local::<v8::Object>::try_from(options) {
        let Some(timeline) = options.get(scope, v8str(scope, "timeline").into()) else {
            return;
        };
        timeline
    } else {
        v8::undefined(scope).into()
    };
    let timeline = if timeline_option.is_undefined() {
        timeline::element_timeline(scope, args.this())
            .map_or_else(|| v8::null(scope).into(), Into::into)
    } else {
        timeline_option
    };
    let Some(animation) = constructor.new_instance(scope, &[effect, timeline]) else {
        rv.set_undefined();
        return;
    };
    if !args.get(0).is_null_or_undefined() || !args.get(1).is_null_or_undefined() {
        animation_play(scope, animation);
    }
    rv.set(animation.into());
}

fn element_get_animations_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if let Some(api) = animations::prelude_api(scope)
        && animations::forward_call(scope, api, "getAnimations", &args, &mut rv)
    {
        return;
    }
    let mut animations = element_registry::for_element(scope, args.this())
        .into_iter()
        .map(v8::Local::<v8::Value>::from)
        .collect::<Vec<_>>();
    if let Ok((runtime_ptr, handle)) = node_runtime_and_handle_from_object(scope, args.this()) {
        let runtime = unsafe { &*runtime_ptr };
        if crate::native_bridge::element::css_animation_start_applies(runtime, handle)
            && let Some(animation) = new_running_animation(scope)
        {
            set_private_value(
                scope,
                animation,
                CSS_ANIMATION_TARGET_SLOT,
                args.this().into(),
            );
            animations.push(animation.into());
        }
    }
    rv.set(v8::Array::new_with_elements(scope, &animations).into());
}

/// `document.getAnimations()`: the animations of every element in the
/// document, in tree order (Web Animations 1, section 5.7).
fn document_get_animations_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if let Some(api) = animations::prelude_api(scope)
        && animations::forward_call(scope, api, "documentGetAnimations", &args, &mut rv)
    {
        return;
    }
    let document = args.this();
    let mut animations = Vec::new();
    let elements = v8::String::new(scope, "*")
        .and_then(|selector| {
            let method = document
                .get(scope, v8str(scope, "querySelectorAll").into())
                .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())?;
            method.call(scope, document.into(), &[selector.into()])
        })
        .and_then(|list| v8::Local::<v8::Object>::try_from(list).ok());
    if let Some(list) = elements {
        let length = list
            .get(scope, v8str(scope, "length").into())
            .and_then(|value| value.uint32_value(scope))
            .unwrap_or(0);
        for index in 0..length {
            let Some(element) = list
                .get_index(scope, index)
                .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
            else {
                continue;
            };
            animations.extend(
                element_registry::for_element(scope, element)
                    .into_iter()
                    .map(v8::Local::<v8::Value>::from),
            );
            if let Ok((runtime_ptr, handle)) = node_runtime_and_handle_from_object(scope, element) {
                let runtime = unsafe { &*runtime_ptr };
                if crate::native_bridge::element::css_animation_start_applies(runtime, handle)
                    && let Some(animation) = new_running_animation(scope)
                {
                    set_private_value(
                        scope,
                        animation,
                        CSS_ANIMATION_TARGET_SLOT,
                        element.into(),
                    );
                    animations.push(animation.into());
                }
            }
        }
    }
    rv.set(v8::Array::new_with_elements(scope, &animations).into());
}

fn new_keyframe_effect_for_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: v8::Local<'s, v8::Object>,
    keyframes: v8::Local<'s, v8::Value>,
    options: v8::Local<'s, v8::Value>,
) -> Option<v8::Local<'s, v8::Object>> {
    let constructor = global_constructor_object(scope, "KeyframeEffect")
        .and_then(|constructor| v8::Local::<v8::Function>::try_from(constructor).ok())?;
    constructor.new_instance(scope, &[target.into(), keyframes, options])
}

fn new_running_animation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Object>> {
    let constructor = global_constructor_object(scope, "Animation")
        .and_then(|constructor| v8::Local::<v8::Function>::try_from(constructor).ok())?;
    let animation = constructor.new_instance(scope, &[])?;
    set_animation_play_state(scope, animation, "running");
    Some(animation)
}

fn commit_css_animation_styles<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: v8::Local<'s, v8::Object>,
) {
    let Ok((runtime_ptr, handle)) = node_runtime_and_handle_from_object(scope, target) else {
        return;
    };
    let runtime = unsafe { &*runtime_ptr };
    let Some(transform) =
        crate::native_bridge::element::active_css_animation_transform_value(runtime, handle)
    else {
        return;
    };
    set_target_style_property(scope, target, "transform", &transform);
}

fn animation_play<'s>(scope: &mut v8::PinScope<'s, '_>, animation: v8::Local<'s, v8::Object>) {
    if animation_play_state(scope, animation) == "running" {
        return;
    }
    apply_animation_effect_style(scope, animation);
    set_animation_play_state(scope, animation, "running");
    element_registry::register(scope, animation);
    let token = bump_animation_finish_token(scope, animation);
    if animation_end_time(scope, animation).is_infinite() {
        return;
    }
    let payload = AnimationFinishMicrotaskPayloadDeclaration::new(animation, token as f64)
        .bind(scope)
        .expect("Animation finish microtask payload declaration should bind");
    if let Some(callback) = v8::Function::builder(animation_finish_microtask_callback)
        .data(payload.into())
        .build(scope)
    {
        scope.enqueue_microtask(callback);
    }
}

fn apply_animation_effect_style<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
) {
    let Some((target, background_image)) =
        animation_effect_style_property(scope, animation, &["backgroundImage", "background-image"])
    else {
        return;
    };
    set_target_background_image(scope, target, &background_image);
}

fn commit_animation_effect_styles<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
) {
    for (target, property, value) in animation_effect_committable_style_properties(scope, animation)
    {
        set_target_style_property(scope, target, property, &value);
    }
}

fn clear_animation_effect_style<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
) {
    let Some(effect) = get_private_object(scope, animation, ANIMATION_EFFECT_SLOT) else {
        return;
    };
    let Some(target) = get_private_object(scope, effect, KEYFRAME_EFFECT_TARGET_SLOT) else {
        return;
    };
    set_target_background_image(scope, target, "");
}

fn animation_effect_committable_style_properties<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
) -> Vec<(v8::Local<'s, v8::Object>, &'static str, String)> {
    // This only extracts supported Web Animations keyframe object members.
    // CSS property canonicalization and value normalization stay in the
    // CSSStyleDeclaration setter reached by set_target_style_property().
    const COMMITTABLE_PROPERTIES: &[(&str, &[&str])] = &[
        ("backgroundImage", &["backgroundImage", "background-image"]),
        ("borderColor", &["borderColor", "border-color"]),
    ];

    let Some(effect) = get_private_object(scope, animation, ANIMATION_EFFECT_SLOT) else {
        return Vec::new();
    };
    let Some(target) = get_private_object(scope, effect, KEYFRAME_EFFECT_TARGET_SLOT) else {
        return Vec::new();
    };
    let Some(keyframes) = get_private_object(scope, effect, KEYFRAME_EFFECT_KEYFRAMES_SLOT) else {
        return Vec::new();
    };
    COMMITTABLE_PROPERTIES
        .iter()
        .filter_map(|(property, keyframe_names)| {
            keyframes_style_value(scope, keyframes, keyframe_names)
                .map(|value| (target, *property, value))
        })
        .collect()
}

fn animation_effect_style_property<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
    keyframe_names: &[&'static str],
) -> Option<(v8::Local<'s, v8::Object>, String)> {
    let effect = get_private_object(scope, animation, ANIMATION_EFFECT_SLOT)?;
    let target = get_private_object(scope, effect, KEYFRAME_EFFECT_TARGET_SLOT)?;
    let keyframes = get_private_object(scope, effect, KEYFRAME_EFFECT_KEYFRAMES_SLOT)?;
    let value = keyframes_style_value(scope, keyframes, keyframe_names)?;
    Some((target, value))
}

fn keyframes_style_value(
    scope: &mut v8::PinScope<'_, '_>,
    keyframes: v8::Local<'_, v8::Object>,
    properties: &[&'static str],
) -> Option<String> {
    let mut committed_value = None;

    if let Ok(array) = v8::Local::<v8::Array>::try_from(keyframes) {
        for index in 0..array.length() {
            let Some(frame) = array.get_index(scope, index) else {
                continue;
            };
            let Ok(frame) = v8::Local::<v8::Object>::try_from(frame) else {
                continue;
            };
            for property in properties {
                if let Some(value) = keyframe_property_value(scope, frame, property) {
                    committed_value = Some(value);
                }
            }
        }
    } else {
        for property in properties {
            if let Some(value) = keyframe_property_value(scope, keyframes, property) {
                committed_value = Some(value);
            }
        }
    }
    committed_value
}

fn keyframe_property_value(
    scope: &mut v8::PinScope<'_, '_>,
    frame: v8::Local<'_, v8::Object>,
    property: &'static str,
) -> Option<String> {
    let value = frame.get(scope, v8str(scope, property).into())?;
    if value.is_null_or_undefined() {
        return None;
    }
    if let Ok(values) = v8::Local::<v8::Array>::try_from(value) {
        let mut last = None;
        for index in 0..values.length() {
            let Some(value) = values.get_index(scope, index) else {
                continue;
            };
            if value.is_null_or_undefined() {
                continue;
            }
            if let Some(value) = value.to_string(scope) {
                last = Some(value.to_rust_string_lossy(scope));
            }
        }
        return last;
    }
    value
        .to_string(scope)
        .map(|value| value.to_rust_string_lossy(scope))
}

fn set_target_background_image<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: v8::Local<'s, v8::Object>,
    value: &str,
) {
    set_target_style_property(scope, target, "backgroundImage", value);
}

fn set_target_style_property<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: v8::Local<'s, v8::Object>,
    property: &str,
    value: &str,
) {
    let Some(style) = target.get(scope, v8str(scope, "style").into()) else {
        return;
    };
    let Ok(style) = v8::Local::<v8::Object>::try_from(style) else {
        return;
    };
    let Some(value) = v8::String::new(scope, value) else {
        return;
    };
    let Some(property) = v8::String::new(scope, property) else {
        return;
    };
    let _ = style.set(scope, property.into(), value.into());
}

fn animation_finish<'s>(scope: &mut v8::PinScope<'s, '_>, animation: v8::Local<'s, v8::Object>) {
    let current_time = animation_end_time(scope, animation);
    if animation_play_state(scope, animation) == "finished" || current_time.is_infinite() {
        return;
    }
    element_registry::unregister(scope, animation);
    set_animation_play_state(scope, animation, "finished");
    bump_animation_finish_token(scope, animation);
    if let Some(resolve) = get_private_value(scope, animation, ANIMATION_FINISHED_RESOLVE_SLOT)
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
    {
        let _ = resolve.call(scope, v8::undefined(scope).into(), &[animation.into()]);
    }
    if web_api_interfaces::Animation::is_instance(scope, animation)
        && let Some(context) = animation.get_creation_context(scope)
    {
        let scope = &mut v8::ContextScope::new(scope, context);
        let timeline_time = get_private_object(scope, animation, ANIMATION_TIMELINE_SLOT)
            .and_then(|timeline| timeline::current_time(scope, timeline));
        let Some(event) = construct_native_animation_playback_event(
            scope,
            "finish",
            Some(current_time),
            timeline_time,
        ) else {
            return;
        };
        events::mark_event_trusted(scope, event);
        let _ = dispatch_simple_event_target_event(scope, animation, "finish", event);
    }
}

fn animation_end_time<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
) -> f64 {
    get_private_object(scope, animation, ANIMATION_EFFECT_SLOT)
        .and_then(|effect| private_number(scope, effect, KEYFRAME_EFFECT_END_TIME_SLOT))
        .unwrap_or(0.0)
}

fn animation_finish_microtask_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Ok(payload) = v8::Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Some(animation) = get_private_object(scope, payload, ANIMATION_MICROTASK_ANIMATION_SLOT)
    else {
        return;
    };
    let expected_token =
        private_number(scope, payload, ANIMATION_MICROTASK_TOKEN_SLOT).unwrap_or(-1.0);
    let current_token =
        private_number(scope, animation, ANIMATION_FINISH_TOKEN_SLOT).unwrap_or(0.0);
    if (current_token - expected_token).abs() > f64::EPSILON
        || animation_play_state(scope, animation) != "running"
    {
        return;
    }
    animation_finish(scope, animation);
}

fn set_animation_effect_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
    value: v8::Local<'s, v8::Value>,
) {
    let is_current = matches!(
        animation_play_state(scope, animation).as_str(),
        "running" | "paused"
    );
    if is_current {
        element_registry::unregister(scope, animation);
    }
    set_private_value(scope, animation, ANIMATION_EFFECT_SLOT, value);
    if is_current {
        element_registry::register(scope, animation);
    }
}

fn set_animation_start_time_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
    value: v8::Local<'s, v8::Value>,
) {
    let stored = if value.is_null_or_undefined() {
        v8::null(scope).into()
    } else if let Some(number) = value.number_value(scope) {
        v8::Number::new(scope, number).into()
    } else {
        value
    };
    set_private_value(scope, animation, ANIMATION_START_TIME_SLOT, stored);
    if !value.is_null_or_undefined() {
        animation_play(scope, animation);
    }
}

fn animation_play_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
) -> String {
    private_string(scope, animation, ANIMATION_PLAY_STATE_SLOT).unwrap_or_else(|| "idle".to_owned())
}

fn set_animation_play_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
    state: &'static str,
) {
    set_private_value(
        scope,
        animation,
        ANIMATION_PLAY_STATE_SLOT,
        v8str(scope, state).into(),
    );
}

fn bump_animation_finish_token<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    animation: v8::Local<'s, v8::Object>,
) -> u32 {
    let current = private_number(scope, animation, ANIMATION_FINISH_TOKEN_SLOT).unwrap_or(0.0);
    let next = current as u32 + 1;
    set_private_value(
        scope,
        animation,
        ANIMATION_FINISH_TOKEN_SLOT,
        v8::Number::new(scope, next as f64).into(),
    );
    next
}

use crate::util::private_string_property as private_string;

fn private_number<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    slot: &'static str,
) -> Option<f64> {
    get_private_value(scope, object, slot).and_then(|value| value.number_value(scope))
}
