//! Native side of Picture-in-Picture: `native(op, owner, ...args)` over `channel`.

use super::channel::{self, PageEvent};

fn number(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>, index: i32) -> f64 {
    args.get(index).number_value(scope).unwrap_or(0.0)
}

fn uint(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>, index: i32) -> u32 {
    let value = number(scope, args, index);
    if value.is_finite() && value > 0.0 { value.min(f64::from(u32::MAX)) as u32 } else { 0 }
}

enum Reply {
    Undefined,
    Bool(bool),
    Number(f64),
    Text(String),
}

fn run(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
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
        // (op, owner, elementToken, title, width, height) -> request id, 0 without a host
        "enter" => {
            let element = number(scope, args, 2).max(0.0) as u64;
            let title = args.get(3).to_rust_string_lossy(scope);
            let (width, height) = (uint(scope, args, 4), uint(scope, args, 5));
            Ok(Reply::Number(
                channel::enter(owner, element, title, width, height).unwrap_or(0) as f64,
            ))
        }
        // (op, owner, windowId)
        "exit" => {
            channel::exit(owner, number(scope, args, 2).max(0.0) as u64);
            Ok(Reply::Undefined)
        }
        // One event per line, fields separated by tabs:
        // entered, request, window, w, h | failed, request, name, message |
        // left, window | resized, window, w, h
        "poll" => {
            let lines: Vec<String> = channel::take_events(owner)
                .into_iter()
                .map(|event| match event {
                    PageEvent::Entered { request_id, window_id, width, height } => {
                        format!("entered\t{request_id}\t{window_id}\t{width}\t{height}")
                    }
                    PageEvent::Failed { request_id, name, message } => {
                        format!("failed\t{request_id}\t{name}\t{}", message.replace(['\n', '\t'], " "))
                    }
                    PageEvent::Left { window_id } => format!("left\t{window_id}"),
                    PageEvent::Resized { window_id, width, height } => {
                        format!("resized\t{window_id}\t{width}\t{height}")
                    }
                })
                .collect();
            Ok(Reply::Text(lines.join("\n")))
        }
        other => Err(format!("unknown Picture-in-Picture operation {other}")),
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
