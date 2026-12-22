//! Page commands for Settings > Sync (W19), and the upstream UI `account_*`
//! commands mapped onto it.
//!
//! Aries has no paid account. The place where the upstream UI shows "Account" shows
//! "Sync" instead: a sync chain made from a 24-word code or a QR code, with no
//! sign-up (engine/net/aries-sync). The Sync page (overlay
//! `AccountPage.svelte`) uses the `sync_*` commands below. The `account_*`
//! commands that other the upstream UI views still call answer as follows:
//! - `account_get` / `account_refresh`: an "accounts are not available" state,
//!   so hosted-model and billing views hide themselves.
//! - `account_sign_out`, `account_sessions`, `account_revoke_session`: leave the
//!   chain, list the chain's devices, remove a device.
//! - everything else (plans, credits, email, avatar, billing): an error that
//!   says it is not offered in Aries.
//!
//! Handlers run on a page-server thread and may block on the network.

use serde_json::{Value, json};

use super::Answer;

/// Starts the sync engine for this profile. Call once at startup (from
/// `main`) so syncing resumes without opening Settings. Stores register their
/// `aries_sync::SyncSource` with `aries_sync::register_source` before or after.
pub fn start() {
    manager();
}

fn manager() -> &'static aries_sync::SyncManager {
    aries_sync::init(crate::settings::config_dir().join("sync"))
}

const NOT_OFFERED: &str = "Not offered in Aries. Aries has no paid account; use Settings > Sync to sync your data.";

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    if let Some(rest) = command.strip_prefix("sync_") {
        return Some(sync(rest, args));
    }
    if command.starts_with("account_") {
        return Some(account(command, args));
    }
    None
}

fn text<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn to_json<T: serde::Serialize>(value: &T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn changed() {
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit("aries:account-changed", Value::Null);
    }
}

fn sync(name: &str, args: &Value) -> Result<Value, String> {
    let m = manager();
    let err = |e: aries_sync::SyncError| e.to_string();
    match name {
        "state" => to_json(&m.view()),
        // A new chain: returns the 24 words and the QR code (SVG text) to show once.
        "start" => {
            let code = m.start_chain().map_err(err)?;
            changed();
            to_json(&code)
        }
        // Join with the words or with the text of a scanned QR code.
        "join" => {
            let input = text(args, "code").or_else(|| text(args, "words")).or_else(|| text(args, "qr")).unwrap_or("").trim();
            if input.is_empty() {
                return Err("Enter the 24 words or the text of the QR code.".into());
            }
            if input.starts_with("aries-sync:") {
                m.join_qr(input).map_err(err)?;
            } else {
                m.join_words(input).map_err(err)?;
            }
            changed();
            to_json(&m.view())
        }
        // The words and a fresh QR code of the chain this device is in.
        "show_code" => to_json(&m.show_code().map_err(err)?),
        "set_enabled" => {
            let id = text(args, "id").ok_or("missing data type")?;
            let on = args.get("enabled").and_then(Value::as_bool).ok_or("missing enabled")?;
            if !m.set_enabled(id, on) {
                return Err(format!("unknown data type: {id}"));
            }
            changed();
            to_json(&m.view())
        }
        "set_device_name" => {
            m.set_device_name(text(args, "name").unwrap_or(""));
            to_json(&m.view())
        }
        "devices" => to_json(&m.devices().map_err(err)?),
        "remove_device" => {
            let id = text(args, "id").ok_or("missing device")?;
            let removed = m.remove_device(id).map_err(err)?;
            changed();
            Ok(json!({ "removed": removed }))
        }
        "now" => {
            let report = m.sync_now_blocking().map_err(err)?;
            changed();
            to_json(&report)
        }
        // Stop syncing here; other devices and server copies stay.
        "leave" => {
            m.leave();
            changed();
            to_json(&m.view())
        }
        // Delete the chain and every record from the server.
        "destroy_chain" => {
            m.destroy_chain().map_err(err)?;
            changed();
            to_json(&m.view())
        }
        _ => Err(format!("unknown sync command: sync_{name}")),
    }
}

/// An `AccountV1` (the upstream UI's account state) for "no account service here".
fn no_account() -> Value {
    json!({
        "version": 1,
        "available": false,
        "server": aries_sync::DEFAULT_SERVER,
        "custom_server": false,
        "hosted_models": false,
        "billing": false,
        "signup_open": false,
        "update_required": false,
        "signed_in": false,
        "vault_fault": false,
        "pending_email": null,
        "resend_in": null,
        "email": null,
        "name": null,
        "avatar": null,
        "plan": null,
        "usage": null,
        "subscription": null,
        "offers": [],
        "checkout_open": false,
        "portal_open": false,
        "signup_mode": null,
        "billing_review": false,
        "plan_change": null,
        "notice": null,
        "unsettled": []
    })
}

fn reply() -> Value {
    json!({ "account": no_account(), "fault": null, "retry_after": null })
}

fn account(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        "account_get" | "account_refresh" => Ok(reply()),
        "account_sign_out" => {
            manager().leave();
            changed();
            Ok(reply())
        }
        // the upstream UI lists signed-in sessions; Aries lists the chain's devices.
        "account_sessions" => {
            let sessions: Vec<Value> = match manager().devices() {
                Ok(devices) => devices
                    .into_iter()
                    .map(|d| {
                        json!({
                            "id": d.id,
                            "device": d.name,
                            "created_at": null,
                            "last_used_at": d.last_seen,
                            "current": d.current
                        })
                    })
                    .collect(),
                Err(_) => Vec::new(),
            };
            Ok(json!({ "sessions": sessions, "fault": null }))
        }
        "account_revoke_session" => {
            let id = text(args, "id").ok_or("missing device")?;
            manager().remove_device(id).map_err(|e| e.to_string())?;
            changed();
            Ok(reply())
        }
        // Paid plans, credits, email sign-in, avatar, export, deletion and the
        // billing portal do not exist in Aries.
        _ => Err(NOT_OFFERED.to_owned()),
    }
}
