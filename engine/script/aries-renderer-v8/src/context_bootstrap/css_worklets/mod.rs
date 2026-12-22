//! CSS Paint API and CSS Layout API worklets.
//!
//! * `CSS.paintWorklet.addModule()`, `registerPaint()`, `paint()` in CSS
//!   (`background-image`, `mask-image`, `border-image-source`),
//!   `PaintRenderingContext2D`, `PaintSize`, input properties and arguments.
//! * `CSS.layoutWorklet.addModule()`, `registerLayout()`, `display:
//!   layout(<name>)`, `LayoutChild`, `LayoutFragment`, `FragmentResult`,
//!   `IntrinsicSizes`, `LayoutConstraints`, `LayoutEdges`.
//!
//! Both follow the AudioWorklet pattern of the Web Audio module: the page
//! realm gets a private script layer (`window.js`) and every worklet module
//! runs in its own dedicated worker (`scope.js`, own thread and V8 isolate)
//! that polls a native queue. The queue, the registries, the paint image cache
//! and the layout round trip live in [`store`], which implements
//! `aries_layout::CssWorkletHost`; the layout crate calls it while it lays
//! out and paints. Paint pixels are drawn on an OffscreenCanvas 2D context,
//! which the engine rasterizes with `aries-canvas`.
//!
//! Hooks (the parent wires them; see the task report):
//! * `mod css_worklets;` in `context_bootstrap.rs`.
//! * `install_window_realm` next to the other Window realm installers.
//! * `install_worklet_realm` at the end of the worker realm bootstrap.
//! * `install_layout_host` once at renderer start.
//! * `set_invalidation_hook` once, to request a rendering update.
//! * `activate_document` around layout and paint capture of a window.
//! * `close_document` when a window realm is destroyed.

use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use std::time::Duration;

use aries_layout::{LayoutWorkletDefinition, PaintWorkletDefinition};

use crate::util::{get_private_value, set_private_value, throw_type_error, v8_string, v8str};

pub(crate) mod store;

use store::{CssWorkletStore, Invalidation, WorkletKind};
pub(crate) use store::ActiveDocumentGuard;

const WINDOW_JS: &str = include_str!("window.js");
const SCOPE_JS: &str = include_str!("scope.js");
const INSTALLED: &str = "__ariesCssWorkletsInstalled";
const DOCUMENT_ID: &str = "__ariesCssWorkletDocument";
const REALM_SEALED: &str = "__ariesCssWorkletRealm";
const IMPORT_ALLOWED: &str = "__ariesCssWorkletImportAllowed";
/// Longest a worklet thread blocks in one `cw.next` call.
const MAX_NEXT_WAIT_MS: u64 = 100;

/// Makes the layout crate ask this store for `paint()` images and
/// `display: layout()` results. Call once at renderer start.
pub(crate) fn install_layout_host() {
    CssWorkletStore::install_as_layout_host();
}

/// Installs the hook that turns a finished paint image or a new registration
/// into a rendering update. `Invalidation::Layout` needs full layout, because
/// a class registering after first layout changes the box tree's results.
/// Invalidations reported by worklet threads and not yet applied by the
/// page: document id to "needs layout".
static PENDING_INVALIDATIONS: std::sync::Mutex<std::collections::BTreeMap<u64, bool>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The page wakers of the worklet documents (`cw.watch`).
static WORKLET_WAKERS: std::sync::Mutex<
    std::collections::BTreeMap<u64, std::sync::Weak<crate::native_bridge::PageWaker>>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// The hook every page uses: a worklet thread records the invalidation and
/// wakes the page's event loop through its page waker, which queues a page
/// task that relayouts (`page_wakers.rs`). A page without a waker applies it
/// from its fallback watch (`cw.invalidate`).
pub(crate) fn install_page_invalidation_hook() {
    set_invalidation_hook(|document, layout| {
        {
            let mut pending = PENDING_INVALIDATIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let entry = pending.entry(document).or_insert(false);
            *entry |= layout;
        }
        let waker = WORKLET_WAKERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&document)
            .and_then(std::sync::Weak::upgrade);
        if let Some(waker) = waker {
            waker.wake(crate::native_bridge::WAKE_CSS_WORKLET);
        }
    });
}

fn take_pending_invalidation(document: u64) -> Option<bool> {
    PENDING_INVALIDATIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&document)
}

/// Takes the invalidation waiting for `document`; true when there was one.
pub(crate) fn take_invalidation(document: u64) -> bool {
    take_pending_invalidation(document).is_some()
}

pub(crate) fn set_invalidation_hook(hook: impl Fn(u64, bool) + Send + Sync + 'static) {
    CssWorkletStore::global().set_invalidation_hook(Some(std::sync::Arc::new(
        move |document, what| hook(document, what == Invalidation::Layout),
    )));
}

/// The worklet document of a window realm, if its worklets are installed.
pub(crate) fn window_document_id(scope: &mut v8::PinScope<'_, '_>) -> Option<u64> {
    let global = scope.get_current_context().global(scope);
    get_private_value(scope, global, DOCUMENT_ID)
        .and_then(|value| value.number_value(scope))
        .map(|id| id as u64)
}

/// Marks `document` as the one being laid out or painted until the guard drops.
pub(crate) fn activate_document(document: u64) -> ActiveDocumentGuard {
    ActiveDocumentGuard::new(document)
}

/// How `import()` is treated in the current realm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkletImport {
    /// Not a CSS worklet realm: ordinary dynamic import rules apply.
    NotWorklet,
    /// The one module load the worklet host requested.
    Allowed,
    /// Anything else: `import()` is disallowed on a WorkletGlobalScope.
    Forbidden,
}

/// Decides a dynamic `import(specifier)`. The allowance is private state that
/// only the native bridge can set, and it is used up by the first import that
/// consumes it, so page code in the worklet cannot import anything.
pub(crate) fn dynamic_import_decision(scope: &mut v8::PinScope<'_, '_>, specifier: &str) -> WorkletImport {
    let global = scope.get_current_context().global(scope);
    if get_private_value(scope, global, REALM_SEALED).is_none() {
        return WorkletImport::NotWorklet;
    }
    let allowed = get_private_value(scope, global, IMPORT_ALLOWED)
        .filter(|value| value.is_string())
        .map(|value| value.to_rust_string_lossy(scope));
    let null = v8::null(scope);
    set_private_value(scope, global, IMPORT_ALLOWED, null.into());
    if allowed.as_deref() == Some(specifier) {
        WorkletImport::Allowed
    } else {
        WorkletImport::Forbidden
    }
}

/// Ends a window's worklet document. Idempotent.
pub(crate) fn close_document(document: u64) {
    let _ = take_pending_invalidation(document);
    WORKLET_WAKERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&document);
    CssWorkletStore::global().close_document(document);
}

/// Installs `CSS.paintWorklet` and `CSS.layoutWorklet` into the current Window
/// realm. Safe to call twice.
pub(in crate::context_bootstrap) fn install_window_realm(scope: &mut v8::PinScope<'_, '_>) -> Result<()> {
    let global = scope.get_current_context().global(scope);
    if get_private_value(scope, global, INSTALLED).is_some() {
        return Ok(());
    }
    let document = CssWorkletStore::global().open_document();
    let id_value = v8::Number::new(scope, document as f64);
    set_private_value(scope, global, DOCUMENT_ID, id_value.into());
    run_shim(scope, WINDOW_JS, global, Some(document))?;
    set_private_value(scope, global, INSTALLED, v8::Boolean::new(scope, true).into());
    Ok(())
}

/// Installs the Paint/LayoutWorkletGlobalScope into the current worker realm.
/// The script does nothing unless the worker was created by a CSS worklet
/// (its name starts with `aries-css-worklet:`).
pub(in crate::context_bootstrap) fn install_worklet_realm(scope: &mut v8::PinScope<'_, '_>) -> Result<()> {
    let global = scope.get_current_context().global(scope);
    if get_private_value(scope, global, INSTALLED).is_some() {
        return Ok(());
    }
    run_shim(scope, SCOPE_JS, global, None)?;
    set_private_value(scope, global, INSTALLED, v8::Boolean::new(scope, true).into());
    Ok(())
}

/// Evaluates a shim source that is a function `(bridge, global) => {...}`.
fn run_shim<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
    global: v8::Local<'s, v8::Object>,
    document: Option<u64>,
) -> Result<()> {
    let bridge = build_bridge(scope, document).context("failed to build the CSS worklet bridge")?;
    let script = aries_v8_init::code_cache::compile_bootstrap(scope, "css-worklets-shim", source)
        .context("failed to compile the CSS worklet shim")?;
    let function = crate::script_execution::execute_compiled_script(scope, script)
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
        .context("the CSS worklet shim did not evaluate to a function")?;
    let receiver = v8::undefined(scope);
    crate::script_execution::call_function(scope, function, receiver.into(), &[bridge.into(), global.into()])
        .context("the CSS worklet shim threw while installing")?;
    Ok(())
}

fn build_bridge<'s>(scope: &mut v8::PinScope<'s, '_>, document: Option<u64>) -> Result<v8::Local<'s, v8::Object>> {
    let bridge = v8::Object::new(scope);
    let null = v8::null(scope);
    bridge.set_prototype(scope, null.into());
    let function = v8::Function::new(scope, bridge_call).context("bridge function")?;
    let key = v8str(scope, "call");
    bridge.set(scope, key.into(), function.into());
    if let Some(document) = document {
        let key = v8str(scope, "document");
        let value = v8::Number::new(scope, document as f64);
        bridge.set(scope, key.into(), value.into());
    }
    Ok(bridge)
}

/// `call(op, json, bytes?)`: a JSON string argument and an optional buffer.
/// The reply is a string or nothing. A bad operation throws a `TypeError`.
fn bridge_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let op = args.get(0).to_rust_string_lossy(scope);
    let payload = args.get(1).to_rust_string_lossy(scope);
    let data = args.get(2);
    let bytes = if data.is_null_or_undefined() {
        None
    } else {
        aries_v8_util::buffer_source_bytes_from_value(scope, data)
    };
    // The page asks to be woken for this document's invalidations (no polling).
    if op == "cw.watch" {
        let document = serde_json::from_str::<Value>(&payload)
            .ok()
            .and_then(|value| value.get("doc").and_then(Value::as_u64))
            .unwrap_or(0);
        let waker = crate::util::context_host_ptr_from_global_bridge(scope)
            // The host outlives the callbacks of its realm.
            .and_then(|host| unsafe { &mut *host }.page_waker(scope));
        let watching = match waker {
            Some(waker) if document != 0 => {
                WORKLET_WAKERS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(document, std::sync::Arc::downgrade(&waker));
                // An invalidation that came before the watch started.
                if PENDING_INVALIDATIONS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .contains_key(&document)
                {
                    waker.wake(crate::native_bridge::WAKE_CSS_WORKLET);
                }
                true
            }
            _ => false,
        };
        rv.set(v8str(scope, if watching { "true" } else { "false" }).into());
        return;
    }
    // A worklet thread finished a paint image or a registration changed
    // results: the page lays out (and paints) again. Fallback watch for a
    // page without a waker. Needs the page host.
    if op == "cw.invalidate" {
        let document = serde_json::from_str::<Value>(&payload)
            .ok()
            .and_then(|value| value.get("doc").and_then(Value::as_u64))
            .unwrap_or(0);
        let changed = take_pending_invalidation(document).is_some();
        if changed && let Some(host) = crate::util::context_host_ptr_from_global_bridge(scope) {
            // The host outlives the callbacks of its realm.
            unsafe { &*host }.note_realtime_layout_input_change();
        }
        rv.set(v8str(scope, if changed { "true" } else { "false" }).into());
        return;
    }
    // These two need the calling realm, so they are handled before dispatch.
    if op == "cw.sealRealm" || op == "cw.allowImport" {
        let global = scope.get_current_context().global(scope);
        if op == "cw.sealRealm" {
            set_private_value(scope, global, REALM_SEALED, v8::Boolean::new(scope, true).into());
        } else if let Some(url) = serde_json::from_str::<Value>(&payload)
            .ok()
            .and_then(|value| value.get("url").and_then(Value::as_str).map(str::to_owned))
            && let Some(value) = v8_string(scope, &url)
        {
            set_private_value(scope, global, IMPORT_ALLOWED, value.into());
        }
        return;
    }
    match dispatch(&op, &payload, bytes) {
        Ok(Some(text)) => {
            if let Some(value) = v8_string(scope, &text) {
                rv.set(value.into());
            }
        }
        Ok(None) => {}
        Err(message) => throw_type_error(scope, &message),
    }
}

fn string_list(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

fn dispatch(op: &str, payload: &str, bytes: Option<Vec<u8>>) -> Result<Option<String>, String> {
    let args: Value = serde_json::from_str(payload).map_err(|error| error.to_string())?;
    let store = CssWorkletStore::global();
    let document = args.get("doc").and_then(Value::as_u64).unwrap_or(0);
    let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let unsigned = |key: &str| args.get(key).and_then(Value::as_u64).unwrap_or(0);
    let flag = |key: &str| args.get(key).and_then(Value::as_bool).unwrap_or(false);
    match op {
        // ---- Window realm -------------------------------------------------------------------------
        "cw.module" => {
            let kind = WorkletKind::parse(&text("kind")).ok_or("unknown worklet kind")?;
            let accepted = store.queue_module(document, kind, unsigned("req"), text("url"));
            Ok(Some(accepted.to_string()))
        }
        "cw.poll" => {
            let results: Vec<Value> = store
                .take_module_results(document)
                .into_iter()
                .map(|(request, ok, error)| json!([request, ok, error]))
                .collect();
            Ok(Some(Value::Array(results).to_string()))
        }
        "cw.close" => {
            store.close_document(document);
            Ok(None)
        }
        // ---- Worklet realm ------------------------------------------------------------------------
        "cw.next" => {
            let kind = WorkletKind::parse(&text("kind")).ok_or("unknown worklet kind")?;
            let wait = unsigned("timeout").min(MAX_NEXT_WAIT_MS);
            // A closed document is an error so the worker stops its loop.
            let task = store
                .next_task(document, kind, Duration::from_millis(wait))
                .map(|task| task.to_json());
            if task.is_none() && !store.document_exists(document) {
                return Err("the worklet document is closed".to_owned());
            }
            Ok(task)
        }
        "cw.loaded" => {
            store.module_loaded(document, unsigned("req"), flag("ok"), text("error"));
            Ok(None)
        }
        "cw.registerPaint" => {
            let accepted = store.register_paint(
                document,
                text("name"),
                PaintWorkletDefinition {
                    input_properties: string_list(&args, "inputProperties"),
                    input_argument_syntaxes: string_list(&args, "inputArguments"),
                    alpha: args.get("alpha").and_then(Value::as_bool).unwrap_or(true),
                },
            );
            Ok(Some(accepted.to_string()))
        }
        "cw.registerLayout" => {
            let accepted = store.register_layout(
                document,
                text("name"),
                LayoutWorkletDefinition {
                    input_properties: string_list(&args, "inputProperties"),
                    child_input_properties: string_list(&args, "childInputProperties"),
                    has_intrinsic_sizes: flag("hasIntrinsicSizes"),
                },
            );
            Ok(Some(accepted.to_string()))
        }
        "cw.paintDone" => {
            let width = unsigned("width") as u32;
            let height = unsigned("height") as u32;
            let rgba = if flag("ok") { bytes } else { None };
            store.paint_done(document, unsigned("id"), &text("key"), (width, height), rgba);
            Ok(None)
        }
        "cw.layoutDone" => {
            let result = args.get("result").filter(|value| !value.is_null()).cloned();
            store.layout_done(document, unsigned("session"), result);
            Ok(None)
        }
        "cw.childCall" => {
            let what = args.get("what").cloned().unwrap_or(Value::Null);
            let reply = store.child_call(document, unsigned("session"), unsigned("child") as usize, &what);
            Ok(Some(reply))
        }
        other => Err(format!("unknown CSS worklet operation '{other}'")),
    }
}

#[cfg(test)]
mod tests;
