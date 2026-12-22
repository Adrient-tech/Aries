//! WebXR session policy and OpenXR runtime probe.
//!
//! Inline sessions need no hardware: the page-side objects in the renderer
//! (see `context_bootstrap/devices/shim.js`) render through the page's own
//! canvas. This module decides which session modes and features may be
//! created and, for immersive modes, asks the installed OpenXR runtime
//! (Monado, SteamVR) what it offers. The OpenXR loader library is opened at
//! run time on the first query, never at startup.
//!
//! Immersive sessions also need the renderer to share its GPU device with the
//! OpenXR session (a graphics binding). That wiring does not exist yet, so
//! immersive modes stay unavailable until the embedder calls
//! [`set_immersive_rendering_available`]. Until then `isSessionSupported`
//! answers false for them even when a headset is present, instead of
//! pretending.

use crate::error::{DeviceError, Result};
use crate::permission::{self, DeviceKind};
use crate::util::lock;
use serde_json::{Value, json};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static IMMERSIVE_RENDERING: AtomicBool = AtomicBool::new(false);
static PROBE: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

/// Embedder hook: call with `true` once the renderer can hand a GPU device to
/// an OpenXR session. Enables the immersive modes below.
pub fn set_immersive_rendering_available(available: bool) {
    IMMERSIVE_RENDERING.store(available, Ordering::Relaxed);
}

/// Ask the OpenXR runtime what it offers. Cached for ten seconds.
/// The result is `{ found, runtime, runtimeVersion, system, views, orientationTracking,
/// positionTracking, additiveBlend, alphaBlend }` or `{ found: false, reason }`.
pub fn probe_runtime() -> Value {
    if let Some((at, value)) = lock(&PROBE).as_ref()
        && at.elapsed() < Duration::from_secs(10)
    {
        return value.clone();
    }
    let value = probe_now().unwrap_or_else(|reason| json!({ "found": false, "reason": reason }));
    *lock(&PROBE) = Some((Instant::now(), value.clone()));
    value
}

fn probe_now() -> std::result::Result<Value, String> {
    use openxr as xr;
    // SAFETY: loading the system OpenXR loader runs its initialisers.
    let entry = unsafe { xr::Entry::load(&()) }.map_err(|e| format!("no OpenXR loader: {e}"))?;
    let instance = entry
        .create_instance(
            &xr::ApplicationInfo {
                application_name: "Aries",
                application_version: 1,
                engine_name: "Aries",
                engine_version: 1,
                ..Default::default()
            },
            &xr::ExtensionSet::default(),
            &[],
            &(),
        )
        .map_err(|e| format!("no OpenXR runtime: {e}"))?;
    let properties = instance.properties().map_err(|e| e.to_string())?;
    let system = instance
        .system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)
        .map_err(|_| "the runtime reports no headset".to_owned())?;
    let system_properties = instance.system_properties(system).map_err(|e| e.to_string())?;
    let views: Vec<Value> = instance
        .enumerate_view_configuration_views(system, xr::ViewConfigurationType::PRIMARY_STEREO)
        .map_err(|e| e.to_string())?
        .iter()
        .map(|v| json!({ "width": v.recommended_image_rect_width, "height": v.recommended_image_rect_height }))
        .collect();
    let blends = instance
        .enumerate_environment_blend_modes(system, xr::ViewConfigurationType::PRIMARY_STEREO)
        .unwrap_or_default();
    let version = properties.runtime_version;
    Ok(json!({
        "found": true,
        "runtime": properties.runtime_name,
        "runtimeVersion": format!("{}.{}.{}", version.major(), version.minor(), version.patch()),
        "system": system_properties.system_name,
        "views": views,
        "orientationTracking": system_properties.tracking_properties.orientation_tracking,
        "positionTracking": system_properties.tracking_properties.position_tracking,
        "additiveBlend": blends.contains(&xr::EnvironmentBlendMode::ADDITIVE),
        "alphaBlend": blends.contains(&xr::EnvironmentBlendMode::ALPHA_BLEND),
    }))
}

fn immersive_support(mode: &str) -> bool {
    if !IMMERSIVE_RENDERING.load(Ordering::Relaxed) {
        return false;
    }
    let probe = probe_runtime();
    if probe["found"] != json!(true) {
        return false;
    }
    match mode {
        "immersive-vr" => true,
        "immersive-ar" => probe["additiveBlend"] == json!(true) || probe["alphaBlend"] == json!(true),
        _ => false,
    }
}

pub(crate) fn call(origin: &str, op: &str, args: &Value) -> Option<Result<Value>> {
    Some(match op {
        "isSessionSupported" => {
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("");
            Ok(json!({ "supported": mode == "inline" || immersive_support(mode) }))
        }
        // For about pages and diagnostics.
        "probe" => Ok(probe_runtime()),
        "requestSession" => request_session(origin, args),
        _ => return None,
    })
}

fn request_session(origin: &str, args: &Value) -> Result<Value> {
    let mode = args.get("mode").and_then(Value::as_str).unwrap_or("");
    let list = |key: &str| -> Vec<String> {
        args.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default()
    };
    let (required, optional) = (list("requiredFeatures"), list("optionalFeatures"));
    let immersive = mode != "inline";
    if immersive && !immersive_support(mode) {
        return Err(DeviceError::not_supported(if IMMERSIVE_RENDERING.load(Ordering::Relaxed) {
            "no headset runtime is available"
        } else {
            "immersive sessions need a GPU binding to the OpenXR runtime, which this build does not have yet"
        }));
    }
    // Inline sessions can always give "viewer" and "local". Immersive ones add the rest.
    let supported: &[&str] = if immersive {
        &["viewer", "local", "local-floor", "bounded-floor", "unbounded"]
    } else {
        &["viewer", "local"]
    };
    if let Some(missing) = required.iter().find(|f| !supported.contains(&f.as_str())) {
        return Err(DeviceError::not_supported(format!("required feature `{missing}` is not supported")));
    }
    let enabled: Vec<&String> = required
        .iter()
        .chain(optional.iter())
        .filter(|f| supported.contains(&f.as_str()))
        .collect();
    // Inline sessions with only the default features need no prompt.
    let needs_consent = immersive || enabled.iter().any(|f| f.as_str() != "viewer" && f.as_str() != "local");
    let key = format!("session:{}", if immersive { mode } else { "inline" });
    if needs_consent && !permission::is_granted(origin, DeviceKind::Xr, &key) {
        permission::request(origin, DeviceKind::Xr, args.clone(), Vec::new())?;
        permission::grant(origin, DeviceKind::Xr, &key);
    }
    Ok(json!({ "mode": mode, "enabledFeatures": enabled }))
}
