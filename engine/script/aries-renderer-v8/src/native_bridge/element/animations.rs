use crate::document_runtime::{DomHandle, EventTargetHandle};
use crate::native_bridge::PageScriptHost;

use super::css_animation_start_applies;
use super::events::{construct_simple_event, dispatch_public_event};
use super::styles::StyleObservation;

pub(crate) fn queue_animation_start_for_listener_target(
    scope: &mut v8::PinScope<'_, '_>,
    runtime_ptr: *mut PageScriptHost,
    target: EventTargetHandle,
) {
    let _ = unsafe { &mut *runtime_ptr }.queue_animation_start_scan(scope, target);
}

fn active_animation_handles(
    runtime: &PageScriptHost,
    document_handle: DomHandle,
) -> Vec<DomHandle> {
    let mut out = Vec::new();
    let mut stack = vec![document_handle];
    // The traversal has no script callbacks. Share its style observation, then
    // revalidate each candidate separately when dispatching reentrant listeners.
    let mut observation = StyleObservation::new(runtime);
    while let Some(handle) = stack.pop() {
        let Some(node) = runtime.dom_host().node(handle) else {
            continue;
        };
        if node.is_connected()
            && node.as_element().is_some()
            && observation.read(handle).css_animation_start_applies()
        {
            out.push(handle);
        }
        let mut children = runtime.dom_host().child_handles(handle).collect::<Vec<_>>();
        if node.as_element().is_some()
            && let Some(shadow_root) = runtime.dom_host().shadow_root_handle(handle)
        {
            let mut shadow_children = runtime
                .dom_host()
                .child_handles(shadow_root)
                .collect::<Vec<_>>();
            shadow_children.append(&mut children);
            children = shadow_children;
        }
        stack.extend(children.into_iter().rev());
    }
    out
}

/// Run one lightweight compatibility scan inside the exact Document context
/// authorized by the Page rendering-update arbiter.
pub(crate) fn dispatch_animation_start_scan(
    scope: &mut v8::PinScope<'_, '_>,
    runtime_ptr: *mut PageScriptHost,
    document_handle: DomHandle,
    target: EventTargetHandle,
) -> bool {
    match target {
        EventTargetHandle::Window => {
            let runtime = unsafe { &*runtime_ptr };
            let handles = active_animation_handles(runtime, document_handle);
            let mut dispatched = false;
            for handle in handles {
                dispatched |= dispatch_animation_start_if_applies(scope, runtime_ptr, handle);
            }
            dispatched
        }
        EventTargetHandle::Node(handle) => {
            dispatch_animation_start_if_applies(scope, runtime_ptr, handle)
        }
        EventTargetHandle::ChildWindow(_) => false,
    }
}

fn dispatch_animation_start_if_applies(
    scope: &mut v8::PinScope<'_, '_>,
    runtime_ptr: *mut PageScriptHost,
    handle: DomHandle,
) -> bool {
    let runtime = unsafe { &*runtime_ptr };
    // Real CSS animations now fire their own animationstart from the
    // animation timeline (see `dispatch_css_animation_events`). This older
    // listener-time scan stays only for documents without a realtime frame.
    if runtime.has_realtime_layout() {
        return false;
    }
    // Revalidate at dispatch time so listener removal, DOM removal, or style
    // changes between registration and the queued task do not produce stale events.
    if !css_animation_start_applies(runtime, handle) {
        return false;
    }
    if let Some(event) = construct_simple_event(scope, "animationstart", true, false, false) {
        let _ = dispatch_public_event(scope, runtime_ptr, handle, event);
        return true;
    }
    false
}

/// Fires the CSS animation and transition events from one animation tick,
/// in order, on their target elements. Events bubble and cannot be canceled.
pub(crate) fn dispatch_css_animation_events(
    scope: &mut v8::PinScope<'_, '_>,
    runtime_ptr: *mut PageScriptHost,
    events: Vec<crate::style_engine::CssAnimationEvent>,
) {
    for event in events {
        let runtime = unsafe { &*runtime_ptr };
        if !runtime
            .dom_host()
            .node(event.target)
            .is_some_and(|node| node.is_connected())
        {
            continue;
        }
        let Some(object) = construct_simple_event(scope, event.kind.event_type(), true, false, false)
        else {
            continue;
        };
        let name_key = if event.kind.is_transition() {
            "propertyName"
        } else {
            "animationName"
        };
        let set = |scope: &mut v8::PinScope<'_, '_>, key: &str, value: v8::Local<'_, v8::Value>| {
            if let Some(key) = v8::String::new(scope, key) {
                let _ = object.set(scope, key.into(), value);
            }
        };
        if let Some(name) = v8::String::new(scope, &event.name) {
            set(scope, name_key, name.into());
        }
        let elapsed = v8::Number::new(scope, event.elapsed);
        set(scope, "elapsedTime", elapsed.into());
        if let Some(empty) = v8::String::new(scope, "") {
            set(scope, "pseudoElement", empty.into());
        }
        let _ = dispatch_public_event(scope, runtime_ptr, event.target, object);
    }
}
