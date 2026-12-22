//! Desktop-backed web platform APIs: Popover light dismiss, EyeDropper, Screen
//! Wake Lock, Cookie Store, Sanitizer / `setHTML`, Notifications, Push client,
//! speech synthesis and recognition, Payment Request, Geolocation, the system
//! Clipboard, the File System Access pickers and `FileSystemObserver`.
//!
//! # How it is built
//!
//! Each API lives in its own file as a piece of JavaScript (`pub(super) const JS`)
//! that defines or patches the page-visible interface. All of them talk to the
//! desktop through three private native functions handed to the script bundle once,
//! so a page can never reach them:
//!
//! * `native.call(op, json)`: runs a short, non-blocking operation on the script thread.
//!   Only the operations in [`SYNC_OPS`] are accepted.
//! * `native.start(op, json)`: runs any operation on a worker thread and returns a job id.
//! * `native.poll(id)`: the JSON reply once the job is done, `undefined` while it runs.
//!
//! The Rust side applies the security rules in `aries_desktop_bridge::call` (secure
//! context, permission state, per-page file grants). The page's real origin and its
//! DevTools permission overrides are read here, from the host, never from script.
//!
//! The bundle is installed per window realm by [`install`].

mod clipboard;
mod cookie_store;
mod eyedropper;
mod file_pickers;
mod file_system_observer;
mod geolocation;
mod notifications;
mod payment_request;
mod permissions_query;
mod popover;
mod prelude;
mod push;
mod sanitizer;
mod speech_recognition;
mod speech_synthesis;
mod wake_lock;

use file_system_observer::native_opfs;

use crate::{
    script_execution::{call_function, execute_compiled_script},
    util::{context_host_ptr_from_global_bridge, v8_string, v8str},
};
use aries_desktop_bridge::{Context, permissions::State};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

/// Operations that return quickly (local state, a file stat, one D-Bus call that
/// does not wait on a person). Everything else must go through `native.start`.
const SYNC_OPS: &[&str] = &[
    "caps",
    "events.drain",
    "owner.close",
    "perm.query",
    "wake.release",
    "notify.close",
    "payment.can_make",
    "push.get",
    "fsa.stat",
    "fsa.list",
    "fsa.child",
    "fsa.remove",
    "fsa.changes",
    "fsa.unwatch",
];

static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);
/// job id -> `None` while running, `Some(json)` when finished.
static JOBS: Mutex<Option<HashMap<u64, Option<String>>>> = Mutex::new(None);

/// Everything the bridge needs from the page, read on the script thread.
struct CallerContext {
    origin: String,
    /// DevTools / embedder permission overrides, for the names the bridge knows.
    overrides: HashMap<&'static str, State>,
}

fn caller_context(scope: &mut v8::PinScope<'_, '_>) -> Option<CallerContext> {
    let host_ptr = context_host_ptr_from_global_bridge(scope)?;
    let host = unsafe { &*host_ptr };
    let origin = aries_url::origin_ascii_serialization(host.document_url());
    let mut overrides = HashMap::new();
    for name in aries_desktop_bridge::PERMISSION_NAMES {
        match host.permission_state(name) {
            "granted" => {
                overrides.insert(*name, State::Granted);
            }
            "denied" => {
                overrides.insert(*name, State::Denied);
            }
            _ => {}
        }
    }
    Some(CallerContext { origin, overrides })
}

fn run_bridge(owner: u64, caller: &CallerContext, op: &str, args: &str) -> String {
    let overrides = &caller.overrides;
    let host_state = |name: &str| overrides.get(name).copied();
    let context = Context { owner, origin: &caller.origin, host_state: Some(&host_state) };
    aries_desktop_bridge::call_json(&context, op, args)
}

fn error_json(kind: &str, message: &str) -> String {
    serde_json::json!({ "error": { "kind": kind, "message": message } }).to_string()
}

fn owner_of(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>) -> u64 {
    args.data().number_value(scope).map_or(0, |n| n as u64)
}

fn string_arg(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments<'_>, index: i32) -> String {
    args.get(index).to_rust_string_lossy(scope)
}

fn set_string(scope: &mut v8::PinScope<'_, '_>, mut rv: v8::ReturnValue<'_, v8::Value>, text: &str) {
    if let Some(value) = v8_string(scope, text) {
        rv.set(value.into());
    }
}

fn native_call<'s>(scope: &mut v8::PinScope<'s, '_>, args: v8::FunctionCallbackArguments<'s>, rv: v8::ReturnValue<'_, v8::Value>) {
    let owner = owner_of(scope, &args);
    let op = string_arg(scope, &args, 0);
    let json = string_arg(scope, &args, 1);
    let reply = if !SYNC_OPS.contains(&op.as_str()) {
        error_json("invalid", "this operation must be started asynchronously")
    } else if let Some(caller) = caller_context(scope) {
        run_bridge(owner, &caller, &op, &json)
    } else {
        error_json("failed", "the page is gone")
    };
    set_string(scope, rv, &reply);
}

fn native_start<'s>(scope: &mut v8::PinScope<'s, '_>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue<'_, v8::Value>) {
    let owner = owner_of(scope, &args);
    let op = string_arg(scope, &args, 0);
    let json = string_arg(scope, &args, 1);
    let Some(caller) = caller_context(scope) else {
        crate::util::throw_type_error(scope, "the page is gone");
        return;
    };
    let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
    JOBS.lock().get_or_insert_with(HashMap::new).insert(id, None);
    let spawned = std::thread::Builder::new().name("aries-platform-api".into()).spawn(move || {
        let reply = run_bridge(owner, &caller, &op, &json);
        if let Some(jobs) = JOBS.lock().as_mut() {
            jobs.insert(id, Some(reply));
        }
    });
    if spawned.is_err() {
        JOBS.lock().get_or_insert_with(HashMap::new).insert(id, Some(error_json("failed", "could not start a worker thread")));
    }
    rv.set_double(id as f64);
}

fn native_poll<'s>(scope: &mut v8::PinScope<'s, '_>, args: v8::FunctionCallbackArguments<'s>, mut rv: v8::ReturnValue<'_, v8::Value>) {
    let id = args.get(0).number_value(scope).map_or(0, |n| n as u64);
    let finished = {
        let mut guard = JOBS.lock();
        let jobs = guard.get_or_insert_with(HashMap::new);
        match jobs.get(&id).map(|entry| entry.is_some()) {
            Some(true) => jobs.remove(&id).flatten(),
            Some(false) => {
                rv.set_undefined();
                return;
            }
            None => Some(error_json("failed", "unknown job")),
        }
    };
    match finished {
        Some(text) => set_string(scope, rv, &text),
        None => rv.set_undefined(),
    }
}

/// The JavaScript of every module, in install order, after the shared prelude.
fn bundle_source() -> String {
    let modules: &[(&str, &str)] = &[
        ("permissions_query", permissions_query::JS),
        ("popover", popover::JS),
        ("eyedropper", eyedropper::JS),
        ("wake_lock", wake_lock::JS),
        ("cookie_store", cookie_store::JS),
        ("sanitizer", sanitizer::JS),
        ("notifications", notifications::JS),
        ("push", push::JS),
        ("speech_synthesis", speech_synthesis::JS),
        ("speech_recognition", speech_recognition::JS),
        ("payment_request", payment_request::JS),
        ("geolocation", geolocation::JS),
        ("clipboard", clipboard::JS),
        ("file_pickers", file_pickers::JS),
        ("file_system_observer", file_system_observer::JS),
    ];
    let mut source = String::from("(function (native, global) {\n'use strict';\n");
    source.push_str(prelude::JS);
    for (name, body) in modules {
        // A module that fails must not stop the others, so each runs in its own try block.
        source.push_str(&format!("\ntry {{ (function () {{\n{body}\n}})(); }} catch (error) {{ prelude_failed('{name}', error); }}\n"));
    }
    source.push_str("\n})");
    source
}

/// Install the platform APIs into the current window realm. Call once per page
/// realm after the Window interfaces exist (see the report for the call site).
/// Failure is not fatal for the page; the caller should ignore the error.
pub(crate) fn install(scope: &mut v8::PinScope<'_, '_>) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let owner = NEXT_OWNER.fetch_add(1, Ordering::Relaxed);
    let owner_value: v8::Local<'_, v8::Value> = v8::Number::new(scope, owner as f64).into();

    let native = v8::Object::new(scope);
    macro_rules! add_function {
        ($name:literal, $callback:ident) => {{
            let function = v8::Function::builder($callback)
                .data(owner_value)
                .build(scope)
                .context("could not create a platform API function")?;
            let key = v8str(scope, $name);
            let _ = native.set(scope, key.into(), function.into());
        }};
    }
    add_function!("call", native_call);
    add_function!("start", native_start);
    add_function!("poll", native_poll);
    add_function!("opfs", native_opfs);

    let bundle = bundle_source();
    let script = aries_v8_init::code_cache::compile_bootstrap(scope, "platform-apis", &bundle)
        .context("platform API bundle does not compile")?;
    let factory = execute_compiled_script(scope, script)
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
        .context("platform API bundle did not produce a function")?;
    let global = scope.get_current_context().global(scope);
    let receiver = v8::undefined(scope);
    call_function(scope, factory, receiver.into(), &[native.into(), global.into()])
        .context("platform API bundle failed to run")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_ops_never_include_dialogs() {
        for op in ["picker.open", "picker.save", "picker.color", "geo.position", "notify.show", "recognition.start"] {
            assert!(!SYNC_OPS.contains(&op), "{op} can wait on a person or a service");
        }
    }

    #[test]
    fn bundle_defines_the_failure_hook_before_modules() {
        let source = bundle_source();
        assert!(source.find("function prelude_failed").unwrap() < source.find("permissions_query").unwrap());
    }
}
