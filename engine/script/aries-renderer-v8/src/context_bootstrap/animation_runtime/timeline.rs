use super::*;
use crate::native_bridge::WindowEnvironmentSettings;
use crate::native_bridge::document::document_associated_window_for_handle;

const DOCUMENT_TIMELINE_SLOT: &str = "__ariesDocumentTimeline";
const TIMELINE_DOCUMENT_SLOT: &str = "__ariesDocumentTimelineDocument";

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::Document, enumerable)]
pub(super) struct DocumentTimelineAttributeDeclaration {
    #[webapi(accessor_property, getter = document_timeline_getter)]
    timeline: (),
}

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::AnimationTimeline, enumerable)]
pub(super) struct AnimationTimelinePrototypeDeclaration {
    #[webapi(accessor_property, getter = timeline_current_time_getter)]
    current_time: (),
}

fn document_timeline_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    // Once the Web Animations runtime is installed it replaces this accessor on
    // Document.prototype; reading `timeline` again reaches the runtime's timeline. The flag
    // stops a loop when the replacement did not happen.
    const FORWARDING_SLOT: &str = "__ariesDocumentTimelineForwarding";
    let this = args.this();
    if !get_private_value(scope, this, FORWARDING_SLOT).is_some_and(|value| value.is_true())
        && super::animations::prelude_api(scope).is_some()
    {
        let flag = v8::Boolean::new(scope, true);
        set_private_value(scope, this, FORWARDING_SLOT, flag.into());
        let key = v8str(scope, "timeline");
        let forwarded = this.get(scope, key.into());
        let cleared = v8::undefined(scope);
        set_private_value(scope, this, FORWARDING_SLOT, cleared.into());
        if let Some(value) = forwarded
            && !value.is_null_or_undefined()
        {
            rv.set(value);
            return;
        }
    }
    if let Some(timeline) = document_timeline(scope, args.this()) {
        rv.set(timeline.into());
    }
}

fn timeline_current_time_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    match current_time(scope, args.this()) {
        Some(time) => rv.set_double(time),
        None => rv.set_null(),
    }
}

fn document_timeline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    document: v8::Local<'s, v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    let context = document.get_creation_context(scope)?;
    let scope = &mut v8::ContextScope::new(scope, context);
    if let Some(timeline) = get_private_object(scope, document, DOCUMENT_TIMELINE_SLOT) {
        return Some(timeline);
    }
    let timeline = aries_v8_util::new_intrinsic_interface_instance(scope, "DocumentTimeline")?;
    web_api_interfaces::initialize(scope, timeline, "DocumentTimeline").ok()?;
    set_private_value(scope, timeline, TIMELINE_DOCUMENT_SLOT, document.into());
    set_private_value(scope, document, DOCUMENT_TIMELINE_SLOT, timeline.into());
    Some(timeline)
}

pub(super) fn current_document_timeline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Object>> {
    let context = scope.get_current_context();
    let host_ptr = crate::util::context_host_ptr_from_context_slot(context)?;
    let host = unsafe { &*host_ptr };
    let document_handle = WindowEnvironmentSettings::for_current_realm(scope)
        .map(|settings| settings.document_handle())
        .or_else(|| {
            let identity = host.window_execution_context_identity_for_access_check(context)?;
            host.window_document_handle_for_dispatch_scope(identity.dispatch_scope())
        })?;
    let document = unsafe { &mut *host_ptr }.native_bridge_mut().wrap_handle(
        scope,
        host_ptr,
        document_handle,
    )?;
    document_timeline(scope, document)
}

pub(super) fn element_timeline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    element: v8::Local<'s, v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    let (host_ptr, handle) = node_runtime_and_handle_from_object(scope, element).ok()?;
    let document_handle = unsafe { &*host_ptr }
        .dom_host()
        .owner_document_handle(handle)?;
    let document = unsafe { &mut *host_ptr }
        .native_bridge_mut()
        .wrap_handle_for_receiver(scope, host_ptr, element, document_handle)?;
    document_timeline(scope, document)
}

pub(super) fn current_time<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    timeline: v8::Local<'s, v8::Object>,
) -> Option<f64> {
    let document = get_private_object(scope, timeline, TIMELINE_DOCUMENT_SLOT)?;
    let (host_ptr, handle) = node_runtime_and_handle_from_object(scope, document).ok()?;
    let host = unsafe { &*host_ptr };
    let dispatch_scope = host.owner_dispatch_scope_for_node(handle)?;
    if host.window_document_handle_for_dispatch_scope(dispatch_scope) != Some(handle) {
        return None;
    }
    let context = document_associated_window_for_handle(scope, host_ptr, handle)?
        .get_creation_context(scope)?;
    let scope = &mut v8::ContextScope::new(scope, context);
    let origin = performance_runtime::current_window_performance_time_origin_seed(scope)?;
    Some(dom_time_since_origin_millis(origin))
}
