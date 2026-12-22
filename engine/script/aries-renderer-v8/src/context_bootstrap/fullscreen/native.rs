//! Native side of the Fullscreen API: `native(op, ...args)`.

use super::channel::{self, PageEvent};
use crate::native_bridge::node_runtime_and_handle_from_object_or_detached;
use dom::ElementState as AriesStyleElementState;

fn number(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>, index: i32) -> f64 {
    args.get(index).number_value(scope).unwrap_or(0.0)
}

enum Reply {
    Undefined,
    Bool(bool),
    Number(f64),
    Text(String),
}

/// Marks an element as in (or out of) the fullscreen element stack: the DOM
/// flag drives `:fullscreen`, the UA sheet then puts it in the top layer.
fn set_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
    fullscreen: bool,
) -> bool {
    let Ok(object) = v8::Local::<v8::Object>::try_from(value) else {
        return false;
    };
    let Ok((runtime_ptr, handle)) = node_runtime_and_handle_from_object_or_detached(scope, object)
    else {
        return false;
    };
    let runtime = unsafe { &mut *runtime_ptr };
    if runtime.dom_host().element(handle).is_none() {
        return false;
    }
    let old_state = runtime.retained_current_element_state(handle);
    let effects = runtime.dom_host_mut().set_element_fullscreen(handle, fullscreen);
    if effects.did_change() {
        runtime.note_focus_state_changes(effects.style().focus_state_changes());
        runtime.note_element_state_style_activity_with_old_state(
            handle,
            AriesStyleElementState::FULLSCREEN,
            old_state,
        );
        runtime.invalidate_layout_after_interaction_state_change();
    }
    true
}

fn run<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Result<Reply, String> {
    let op = args.get(0).to_rust_string_lossy(scope);
    let owner = number(scope, args, 1).max(0.0) as u64;
    match op.as_str() {
        "open" => Ok(Reply::Number(channel::open_owner() as f64)),
        "close" => {
            channel::close_owner(owner);
            Ok(Reply::Undefined)
        }
        "available" => Ok(Reply::Bool(channel::host_available())),
        // (op, owner) -> request id, 0 without a host
        "enter" => Ok(Reply::Number(channel::enter(owner).unwrap_or(0) as f64)),
        "exit" => {
            channel::exit(owner);
            Ok(Reply::Undefined)
        }
        // (op, 0, element, on)
        "mark" => {
            let on = args.get(3).boolean_value(scope);
            Ok(Reply::Bool(set_element(scope, args.get(2), on)))
        }
        // entered\tid | failed\tid\tmessage | exited
        "poll" => {
            let lines: Vec<String> = channel::take_events(owner)
                .into_iter()
                .map(|event| match event {
                    PageEvent::Entered { request_id } => format!("entered\t{request_id}"),
                    PageEvent::Failed { request_id, message } => {
                        format!("failed\t{request_id}\t{}", message.replace(['\n', '\t'], " "))
                    }
                    PageEvent::Exited => "exited".to_owned(),
                })
                .collect();
            Ok(Reply::Text(lines.join("\n")))
        }
        other => Err(format!("unknown fullscreen operation {other}")),
    }
}

pub(super) fn call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    match run(scope, &args) {
        Ok(Reply::Undefined) => rv.set_undefined(),
        Ok(Reply::Bool(value)) => rv.set_bool(value),
        Ok(Reply::Number(value)) => rv.set_double(value),
        Ok(Reply::Text(value)) => {
            if let Some(string) = v8::String::new(scope, &value) {
                rv.set(string.into());
            }
        }
        Err(message) => aries_v8_util::throw_error(scope, &message),
    }
}
