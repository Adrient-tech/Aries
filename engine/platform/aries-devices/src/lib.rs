//! Hardware device APIs for the Aries browser behind one JSON call surface.
//!
//! The renderer calls [`call`] with an origin, an operation name such as
//! `usb.requestDevice` and a JSON argument string. The answer is a JSON string:
//!
//! * `{"ok": <value>}` the operation finished,
//! * `{"error": {"name": "NotAllowedError", "message": "..."}}` it failed
//!   (`name` is the DOMException name to throw),
//! * `{"pending": <id>}` the operation may block (a chooser is open, a transfer
//!   is running), so it was moved to a worker thread. Ask again with the
//!   operation `poll` and `{"id": <id>}`.
//!
//! Operations that only read a queue (`*.drain`, `gamepad.snapshot`, and a few
//! cheap lookups) are answered immediately. Nothing here touches V8.
//!
//! Permission and the device chooser go through [`DevicePermissionProvider`].
//! Backends are separate cargo features. Their system libraries open on first
//! use only.

mod error;
mod permission;
mod util;

#[cfg(feature = "bluetooth")]
mod bluetooth;
#[cfg(feature = "gamepad")]
mod gamepad;
#[cfg(feature = "hid")]
mod hid;
#[cfg(feature = "midi")]
mod midi;
#[cfg(feature = "serial")]
mod serial;
#[cfg(feature = "usb")]
mod usb;
#[cfg(feature = "xr")]
mod xr;

pub use error::DeviceError;
pub use permission::{
    DeviceCandidate, DeviceDecision, DeviceKind, DevicePermissionProvider, DeviceRequest,
    granted_devices, is_granted, revoke, set_grant_store, set_permission_provider,
};
#[cfg(feature = "xr")]
pub use xr::{probe_runtime as probe_xr_runtime, set_immersive_rendering_available};

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use util::lock;

type Outcome = std::result::Result<Value, DeviceError>;

static NEXT_JOB: AtomicU64 = AtomicU64::new(1);
static JOBS: Mutex<Option<HashMap<u64, (Instant, Option<Outcome>)>>> = Mutex::new(None);

/// Finished jobs nobody collected (the page went away) are dropped after this.
const JOB_TTL: Duration = Duration::from_secs(300);

fn render(outcome: Outcome) -> String {
    match outcome {
        Ok(value) => json!({ "ok": value }).to_string(),
        Err(error) => error.to_json().to_string(),
    }
}

/// Operations answered on the calling thread without blocking.
fn is_immediate(op: &str) -> bool {
    op.ends_with(".drain")
        || matches!(
            op,
            "gamepad.snapshot" | "bluetooth.getDevices" | "bluetooth.connected" | "xr.isSessionSupported"
        )
}

fn dispatch(origin: &str, op: &str, args: &Value) -> Outcome {
    let (module, name) = op.split_once('.').unwrap_or(("", op));
    let routed: Option<Outcome> = match module {
        #[cfg(feature = "usb")]
        "usb" => usb::call(origin, name, args),
        #[cfg(feature = "hid")]
        "hid" => hid::call(origin, name, args),
        #[cfg(feature = "serial")]
        "serial" => serial::call(origin, name, args),
        #[cfg(feature = "midi")]
        "midi" => midi::call(origin, name, args),
        #[cfg(feature = "gamepad")]
        "gamepad" => gamepad::call(origin, name, args),
        #[cfg(feature = "bluetooth")]
        "bluetooth" => bluetooth::call(origin, name, args),
        #[cfg(feature = "xr")]
        "xr" => xr::call(origin, name, args),
        _ => None,
    };
    routed.unwrap_or_else(|| {
        Err(DeviceError::not_supported(format!(
            "`{op}` is not available in this build"
        )))
    })
}

/// Entry point for the renderer. See the module documentation.
pub fn call(origin: &str, op: &str, args_json: &str) -> String {
    let args: Value = match serde_json::from_str(args_json) {
        Ok(args) => args,
        Err(_) => return render(Err(DeviceError::type_error("arguments are not valid JSON"))),
    };
    if op == "poll" {
        let id = args.get("id").and_then(Value::as_u64).unwrap_or(0);
        let mut jobs = lock(&JOBS);
        let jobs = jobs.get_or_insert_with(HashMap::new);
        let finished = jobs.get_mut(&id).map(|(_, slot)| slot.take());
        return match finished {
            Some(Some(outcome)) => {
                jobs.remove(&id);
                render(outcome)
            }
            Some(None) => json!({ "pending": id }).to_string(),
            None => render(Err(DeviceError::invalid_state("unknown device job"))),
        };
    }
    if is_immediate(op) {
        return render(dispatch(origin, op, &args));
    }
    let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
    {
        let mut jobs = lock(&JOBS);
        let jobs = jobs.get_or_insert_with(HashMap::new);
        jobs.retain(|_, (started, _)| started.elapsed() < JOB_TTL);
        jobs.insert(id, (Instant::now(), None));
    }
    let (origin, op, owned_args) = (origin.to_owned(), op.to_owned(), args);
    let spawned = std::thread::Builder::new()
        .name("aries-devices".into())
        .spawn(move || {
            let outcome = dispatch(&origin, &op, &owned_args);
            if let Some((_, slot)) = lock(&JOBS).as_mut().and_then(|j| j.get_mut(&id)) {
                *slot = Some(outcome);
            }
        });
    if let Err(error) = spawned {
        lock(&JOBS).as_mut().map(|j| j.remove(&id));
        return render(Err(DeviceError::network(format!("cannot start a worker: {error}"))));
    }
    json!({ "pending": id }).to_string()
}
