//! Page-facing device APIs: WebUSB, WebHID, Web Serial, Web Bluetooth,
//! Web MIDI, the Gamepad backend and WebXR.
//!
//! The work lives in the `aries-devices` crate (hardware access, permission
//! broker). This module only wires it into a Window realm:
//!
//! * one private native function takes `(op, argsJson)` and returns JSON text,
//! * `shim.js` is evaluated once and receives that function. It defines the
//!   page objects (`navigator.usb`, `navigator.hid`, `navigator.serial`,
//!   `navigator.bluetooth`, `navigator.xr`, `navigator.requestMIDIAccess`) and
//!   replaces `navigator.getGamepads` with a real backend.
//!
//! The native function is never stored on a page-visible object, so a page can
//! not call the broker directly or choose its own origin: the origin is read
//! from the document here, on every call.
//!
//! Call [`install_device_apis`] for secure-context Window realms only, after
//! the Navigator prototype exists. Workers do not get these APIs.

use anyhow::{Result, anyhow};

use super::context_host_ptr_from_global_bridge;
use crate::script_execution::{call_function, execute_compiled_script};
use crate::util::v8_string;

const SHIM: &str = include_str!("shim.js");

/// Evaluate the shim in the current context and hand it the native entry point.
pub(crate) fn install_device_apis(scope: &mut v8::PinScope<'_, '_>) -> Result<()> {
    let native = v8::Function::new(scope, device_call_callback)
        .ok_or_else(|| anyhow!("failed to create the device bridge function"))?;
    let installer = aries_v8_init::code_cache::compile_bootstrap(scope, "devices-shim", SHIM)
        .and_then(|script| execute_compiled_script(scope, script))
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
        .ok_or_else(|| anyhow!("the device API shim did not evaluate to a function"))?;
    let receiver = v8::undefined(scope);
    call_function(scope, installer, receiver.into(), &[native.into()])
        .ok_or_else(|| anyhow!("the device API shim failed to install"))?;
    Ok(())
}

fn device_call_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(op) = args
        .get(0)
        .to_string(scope)
        .map(|value| value.to_rust_string_lossy(scope))
    else {
        return;
    };
    let arguments = args
        .get(1)
        .to_string(scope)
        .map(|value| value.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "{}".to_owned());

    // The origin and Permissions Policy come from the document that owns
    // this realm: the iframe's document inside an iframe, not the top page.
    let child = super::child_browsing_context_handle_for_current_realm_scope(scope);
    let realm = context_host_ptr_from_global_bridge(scope).map(|host_ptr| {
        // SAFETY: the bridge owns the host for the lifetime of this callback.
        let host = unsafe { &*host_ptr };
        let document = child
            .and_then(|handle| host.child_browsing_context_document_handle(handle))
            .unwrap_or_else(|| host.document_handle());
        let url = host.document_url_for_handle(document);
        let policy = host
            .document_permissions_policy_for_document_handle(document)
            .unwrap_or_default();
        (aries_url::origin_ascii_serialization(&url), policy)
    });
    let feature = op.split('.').next().map(|family| match family {
        "xr" => "xr-spatial-tracking",
        other => other,
    });
    let blocked = realm.as_ref().is_some_and(|(_, policy)| match feature {
        Some("gamepad") => !policy.gamepad_enabled(),
        Some(feature) => !policy.device_feature_enabled(feature),
        None => false,
    });
    let answer = match realm.as_ref().map(|(origin, _)| origin.as_str()) {
        _ if blocked => {
            r#"{"error":{"name":"SecurityError","message":"Access to the feature is disallowed by permissions policy."}}"#
                .to_owned()
        }
        Some(origin) if origin != "null" && !origin.is_empty() => {
            aries_devices::call(origin, &op, &arguments)
        }
        _ => r#"{"error":{"name":"SecurityError","message":"Device access needs a document with a real origin."}}"#
            .to_owned(),
    };
    if let Some(text) = v8_string(scope, &answer) {
        rv.set(text.into());
    }
}
