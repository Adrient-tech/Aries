//! Passwords, autofill and passkeys for the built-in pages (W12).
//!
//! Backed by `aries-passwords` (encrypted vault, key in the desktop keyring).
//! Besides the page commands this file exposes plain functions that
//! `browser/password_prompt.rs` and the sync engine call in-process:
//! [`store`], [`passkey_create`], [`passkey_candidates`], [`passkey_get`].
//!
//! Page commands (arguments are camelCase like the other page commands):
//!
//! * `browser_credential_capability`, `browser_passkey_authorization_request`
//! * `passwords_status`, `passwords_list {query}`, `passwords_reveal {id}`,
//!   `passwords_save {url, username, password, note?}`,
//!   `passwords_update {id, username?, password?, note?}`, `passwords_delete {id}`,
//!   `passwords_generate {length?, lowercase?, uppercase?, digits?, symbols?}`,
//!   `passwords_audit`, `passwords_breach_check`, `passwords_breach_check_one {password}`,
//!   `passwords_import {items: [{url, username, password}]}`,
//!   `passwords_import_csv {text | path}`, `passwords_export_csv {path}`,
//!   `passwords_settings {offerSave?, offerFill?, autofillAddresses?, autofillCards?}`,
//!   `passwords_never_list`, `passwords_never_set {origin, never}`
//! * `passkeys_list`, `passkeys_delete {id}`, `passkeys_usb_status`
//! * `autofill_addresses_list|save|delete`, `autofill_cards_list|save|delete`
//! * `passwords_sync_export {since?}`, `passwords_sync_apply {records}` (for W19)

use aries_passwords::generator::{self, GeneratorOptions};
use aries_passwords::passkey::CreateRequest;
use aries_passwords::store::{self as vault_store, PasswordStore};
use aries_passwords::{Address, Card, KeySource, SyncRecord, breach, origin, security_key};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use serde_json::{Value, json};

use super::Answer;

/// Folder of the vault (`<config>/aries/passwords`).
fn vault_dir() -> std::path::PathBuf {
    crate::settings::config_dir().join("passwords")
}

/// The shared store, opened on first use.
pub fn store() -> Result<&'static PasswordStore, String> {
    vault_store::shared(&vault_dir()).map_err(|error| error.to_string())
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    let owned = command.starts_with("passwords_")
        || command.starts_with("passkeys_")
        || command.starts_with("autofill_")
        || matches!(command, "browser_credential_capability" | "browser_passkey_authorization_request");
    if !owned {
        return None;
    }
    Some(run(command, args))
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing {name}"))
}

fn opt_str<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn opt_bool(args: &Value, name: &str) -> Option<bool> {
    args.get(name).and_then(Value::as_bool)
}

fn run(command: &str, args: &Value) -> Result<Value, String> {
    match command {
        "browser_credential_capability" => Ok(capability()),
        // Aries' passkeys need no system permission, so there is never a request to make.
        "browser_passkey_authorization_request" => Ok(Value::Bool(false)),

        "passwords_status" => {
            let store = store()?;
            let settings = store.settings();
            Ok(json!({
                "keySource": match store.key_source() {
                    KeySource::Keyring => "keyring",
                    KeySource::File => "file",
                },
                "logins": store.list_logins("").len(),
                "passkeys": store.list_passkeys().len(),
                "addresses": store.list_addresses().len(),
                "cards": store.list_cards().len(),
                "usbKeys": security_key::available(),
                "settings": settings_json(&settings),
            }))
        }
        "passwords_list" => to_value(store()?.list_logins(opt_str(args, "query").unwrap_or(""))),
        "passwords_reveal" => store()?
            .login_password(str_arg(args, "id")?)
            .map(Value::String)
            .map_err(|e| e.to_string()),
        "passwords_save" => {
            let outcome = store()?
                .save_login(
                    str_arg(args, "url")?,
                    opt_str(args, "username").unwrap_or(""),
                    str_arg(args, "password")?,
                    opt_str(args, "note").unwrap_or(""),
                )
                .map_err(|e| e.to_string())?;
            Ok(outcome_json(&outcome))
        }
        "passwords_update" => store()?
            .update_login(
                str_arg(args, "id")?,
                opt_str(args, "username"),
                opt_str(args, "password"),
                opt_str(args, "note"),
            )
            .map(|()| Value::Bool(true))
            .map_err(|e| e.to_string()),
        "passwords_delete" => store()?
            .delete_login(str_arg(args, "id")?)
            .map(|()| Value::Bool(true))
            .map_err(|e| e.to_string()),
        "passwords_generate" => {
            let mut options = GeneratorOptions::default();
            if let Some(length) = args.get("length").and_then(Value::as_u64) {
                options.length = length as usize;
            }
            options.lowercase = opt_bool(args, "lowercase").unwrap_or(options.lowercase);
            options.uppercase = opt_bool(args, "uppercase").unwrap_or(options.uppercase);
            options.digits = opt_bool(args, "digits").unwrap_or(options.digits);
            options.symbols = opt_bool(args, "symbols").unwrap_or(options.symbols);
            generator::generate(&options).map(Value::String).map_err(|e| e.to_string())
        }
        "passwords_audit" => to_value(store()?.audit()),
        "passwords_breach_check" => {
            let found = store()?.breach_check().map_err(|e| e.to_string())?;
            Ok(Value::Array(
                found.into_iter().map(|(id, count)| json!({ "id": id, "count": count })).collect(),
            ))
        }
        "passwords_breach_check_one" => breach::pwned_count(str_arg(args, "password")?)
            .map(|count| json!({ "count": count }))
            .map_err(|e| e.to_string()),
        "passwords_import" => {
            let items: Vec<(String, String, String)> = args
                .get("items")
                .and_then(Value::as_array)
                .ok_or("missing items")?
                .iter()
                .filter_map(|item| {
                    Some((
                        item.get("url")?.as_str()?.to_owned(),
                        item.get("username").and_then(Value::as_str).unwrap_or("").to_owned(),
                        item.get("password")?.as_str()?.to_owned(),
                    ))
                })
                .collect();
            store()?
                .import_logins(&items)
                .map(|added| json!({ "added": added }))
                .map_err(|e| e.to_string())
        }
        // Export holds every password in the clear: the page must have asked
        // the user to confirm first. Aries writes it where the user chose.
        "passwords_export_csv" => {
            // Without a path the browser's save dialog asks where to write.
            let path = match opt_str(args, "path") {
                Some(path) => std::path::PathBuf::from(path),
                None => match crate::internal_pages::choose_save_path("aries-passwords.csv")? {
                    Some(path) => path,
                    None => return Ok(Value::Bool(false)),
                },
            };
            if !path.is_absolute() {
                return Err("choose a full path for the export".into());
            }
            let text = store()?.export_csv();
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600); // the file holds every password
            }
            let mut file = options.open(&path).map_err(|e| e.to_string())?;
            std::io::Write::write_all(&mut file, text.as_bytes()).map_err(|e| e.to_string())?;
            Ok(Value::Bool(true))
        }
        "passwords_import_csv" => {
            let text = match (opt_str(args, "text"), opt_str(args, "path")) {
                (Some(text), _) => text.to_owned(),
                (None, Some(path)) => std::fs::read_to_string(path).map_err(|e| e.to_string())?,
                (None, None) => return Err("missing text or path".into()),
            };
            store()?
                .import_csv(&text)
                .map(|added| json!({ "added": added }))
                .map_err(|e| e.to_string())
        }
        "passwords_settings" => {
            let settings = store()?
                .set_settings(
                    opt_bool(args, "offerSave"),
                    opt_bool(args, "offerFill"),
                    opt_bool(args, "autofillAddresses"),
                    opt_bool(args, "autofillCards"),
                )
                .map_err(|e| e.to_string())?;
            Ok(settings_json(&settings))
        }
        "passwords_never_list" => Ok(json!(store()?.settings().never_save)),
        "passwords_never_set" => store()?
            .never_save(str_arg(args, "origin")?, opt_bool(args, "never").unwrap_or(true))
            .map(|()| Value::Bool(true))
            .map_err(|e| e.to_string()),

        "passkeys_list" => to_value(store()?.list_passkeys()),
        "passkeys_delete" => store()?
            .delete_passkey(str_arg(args, "id")?)
            .map(|()| Value::Bool(true))
            .map_err(|e| e.to_string()),
        "passkeys_usb_status" => Ok(json!({ "available": security_key::available() })),

        "autofill_addresses_list" => to_value(store()?.list_addresses()),
        "autofill_addresses_save" => {
            let address: Address = serde_json::from_value(args.get("address").cloned().ok_or("missing address")?)
                .map_err(|e| e.to_string())?;
            store()?.save_address(address).map(Value::String).map_err(|e| e.to_string())
        }
        "autofill_addresses_delete" => store()?
            .delete_address(str_arg(args, "id")?)
            .map(|()| Value::Bool(true))
            .map_err(|e| e.to_string()),
        "autofill_cards_list" => to_value(store()?.list_cards()),
        "autofill_cards_save" => {
            let card: Card = serde_json::from_value(args.get("card").cloned().ok_or("missing card")?)
                .map_err(|e| e.to_string())?;
            store()?.save_card(card).map(Value::String).map_err(|e| e.to_string())
        }
        "autofill_cards_delete" => store()?
            .delete_card(str_arg(args, "id")?)
            .map(|()| Value::Bool(true))
            .map_err(|e| e.to_string()),

        "passwords_sync_export" => to_value(store()?.export_records(args.get("since").and_then(Value::as_u64).unwrap_or(0))),
        "passwords_sync_apply" => {
            let records: Vec<SyncRecord> =
                serde_json::from_value(args.get("records").cloned().ok_or("missing records")?)
                    .map_err(|e| e.to_string())?;
            store()?
                .apply_remote(&records)
                .map(|changed| json!({ "changed": changed }))
                .map_err(|e| e.to_string())
        }
        other => Err(format!("unknown passwords command {other}")),
    }
}

fn to_value<T: serde::Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn outcome_json(outcome: &aries_passwords::SaveOutcome) -> Value {
    use aries_passwords::SaveOutcome::*;
    match outcome {
        Added(id) => json!({ "result": "added", "id": id }),
        Updated(id) => json!({ "result": "updated", "id": id }),
        Unchanged(id) => json!({ "result": "unchanged", "id": id }),
    }
}

fn settings_json(settings: &aries_passwords::AutofillSettings) -> Value {
    json!({
        "offerSave": settings.offer_save,
        "offerFill": settings.offer_fill,
        "autofillAddresses": settings.autofill_addresses,
        "autofillCards": settings.autofill_cards,
        "neverSave": settings.never_save,
    })
}

/// `BrowserCredentialCapabilityView` for the Settings > Privacy passkey row.
/// Aries' own passkeys need no permission: "authorized" when the vault can be
/// used (or does not exist yet and will be created on first use).
fn capability() -> Value {
    let usable = !vault_dir().join("vault.bin").exists() || store().is_ok();
    json!({
        "system_password_autofill": false,
        "passkey_authorization": if usable { "authorized" } else { "unavailable" },
        "can_request_passkey_authorization": false,
    })
}

// ---- passkeys for navigator.credentials ---------------------------------
//
// The page shim (`credentials_shim.js`) sends a request; the window code in
// `password_prompt.rs` asks the user, then calls these. Errors are strings
// `"<DOMException name>: message"` that the shim turns into a DOMException.

fn b64(value: &Value, name: &str) -> Result<Vec<u8>, String> {
    let text = value.get(name).and_then(Value::as_str).ok_or_else(|| format!("TypeError: missing {name}"))?;
    B64URL.decode(text).map_err(|_| format!("TypeError: {name} is not base64url"))
}

fn b64_list(value: &Value, name: &str) -> Result<Vec<Vec<u8>>, String> {
    let Some(list) = value.get(name).and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    list.iter()
        .map(|item| {
            item.as_str()
                .and_then(|s| B64URL.decode(s).ok())
                .ok_or_else(|| format!("TypeError: {name} has a bad entry"))
        })
        .collect()
}

/// Checks the page may use `rp_id` and returns `(origin, rp_id)`. The page
/// URL is the one the browser knows, never one the page reports. Needs a
/// secure context (https, or http on localhost).
fn relying_party(page_url: &str, requested: Option<&str>) -> Result<(String, String), String> {
    let origin = origin::origin_of(page_url).ok_or("SecurityError: not a web page")?;
    let host = origin::host_of(page_url).ok_or("SecurityError: not a web page")?;
    let local = host == "localhost";
    if !origin.starts_with("https://") && !local {
        return Err("SecurityError: passkeys need a secure (https) page".into());
    }
    let rp_id = requested.map_or_else(|| host.clone(), str::to_ascii_lowercase);
    let suffix_ok = host == rp_id || host.ends_with(&format!(".{rp_id}"));
    // Without a public-suffix list, at least refuse single-label ids ("com").
    if !suffix_ok || (!rp_id.contains('.') && rp_id != "localhost") {
        return Err("SecurityError: the relying party id does not match this site".into());
    }
    Ok((origin, rp_id))
}

fn client_data(kind: &str, challenge: &[u8], origin: &str) -> String {
    json!({
        "type": kind,
        "challenge": B64URL.encode(challenge),
        "origin": origin,
        "crossOrigin": false,
    })
    .to_string()
}

fn enc(bytes: &[u8]) -> String {
    B64URL.encode(bytes)
}

/// Makes a passkey (`navigator.credentials.create({publicKey})`) after the
/// user agreed. Request keys: `rpId?`, `rpName?`, `challenge`, `userId`,
/// `userName`, `displayName`, `excludeIds`, `authenticator` ("platform" or
/// "usb"), `pin?`, `residentKey?`.
pub fn passkey_create(page_url: &str, request: &Value) -> Result<Value, String> {
    let (origin, rp_id) = relying_party(page_url, opt_str(request, "rpId"))?;
    let challenge = b64(request, "challenge")?;
    let user_id = b64(request, "userId")?;
    if user_id.is_empty() || user_id.len() > 64 {
        return Err("TypeError: user.id must be 1 to 64 bytes".into());
    }
    let user_name = opt_str(request, "userName").unwrap_or("");
    let display = opt_str(request, "displayName").unwrap_or(user_name);
    let rp_name = opt_str(request, "rpName").unwrap_or(&rp_id);
    let exclude = b64_list(request, "excludeIds")?;
    let client_data_json = client_data("webauthn.create", &challenge, &origin);

    if opt_str(request, "authenticator") == Some("usb") {
        let created = security_key::make_credential(
            &rp_id,
            client_data_json.as_bytes(),
            &user_id,
            user_name,
            display,
            opt_str(request, "pin"),
            opt_bool(request, "residentKey").unwrap_or(false),
            &exclude,
        )
        .map_err(|e| format!("NotAllowedError: {e}"))?;
        return Ok(json!({
            "id": enc(&created.credential_id),
            "authData": enc(&created.auth_data),
            "attestationObject": enc(&created.attestation_object),
            "publicKey": created.public_key_spki.as_deref().map(enc),
            "publicKeyAlgorithm": -7,
            "transports": ["usb"],
            "clientDataJSON": enc(client_data_json.as_bytes()),
        }));
    }

    let store = store().map_err(|e| format!("NotAllowedError: {e}"))?;
    if store.has_passkey(&rp_id, &exclude) {
        return Err("InvalidStateError: a passkey for this account already exists".into());
    }
    let created = store
        .create_passkey(&CreateRequest {
            rp_id: &rp_id,
            rp_name,
            user_handle: &user_id,
            user_name,
            display_name: display,
        })
        .map_err(|e| format!("NotAllowedError: {e}"))?;
    Ok(json!({
        "id": enc(&created.credential_id),
        "authData": enc(&created.auth_data),
        "attestationObject": enc(&created.attestation_object),
        "publicKey": enc(&created.public_key_spki),
        "publicKeyAlgorithm": created.public_key_algorithm,
        "transports": ["internal"],
        "clientDataJSON": enc(client_data_json.as_bytes()),
    }))
}

/// Lists what can answer `navigator.credentials.get({publicKey})`: the Aries
/// passkeys for the site and whether a USB key is plugged in. The window
/// shows this to the user. Request keys: `rpId?`, `allowIds`.
pub fn passkey_candidates(page_url: &str, request: &Value) -> Result<Value, String> {
    let (_, rp_id) = relying_party(page_url, opt_str(request, "rpId"))?;
    let allow = b64_list(request, "allowIds")?;
    let passkeys = store().map_err(|e| format!("NotAllowedError: {e}"))?.passkeys_for(&rp_id, &allow);
    Ok(json!({
        "rpId": rp_id,
        "passkeys": passkeys,
        "usbAvailable": security_key::available(),
    }))
}

/// Signs an assertion once the user chose. Request keys: `rpId?`,
/// `challenge`, `allowIds`, `credentialId` (a platform passkey chosen from
/// [`passkey_candidates`]) or `authenticator: "usb"` with `pin?`.
pub fn passkey_get(page_url: &str, request: &Value) -> Result<Value, String> {
    let (origin, rp_id) = relying_party(page_url, opt_str(request, "rpId"))?;
    let challenge = b64(request, "challenge")?;
    let client_data_json = client_data("webauthn.get", &challenge, &origin);

    let asserted = if opt_str(request, "authenticator") == Some("usb") {
        let allow = b64_list(request, "allowIds")?;
        security_key::get_assertion(&rp_id, client_data_json.as_bytes(), &allow, opt_str(request, "pin"))
            .map_err(|e| format!("NotAllowedError: {e}"))?
    } else {
        let id = opt_str(request, "credentialId").ok_or("NotAllowedError: no passkey chosen")?;
        store()
            .map_err(|e| format!("NotAllowedError: {e}"))?
            .assert_passkey(id, &rp_id, client_data_json.as_bytes())
            .map_err(|e| format!("NotAllowedError: {e}"))?
    };
    Ok(json!({
        "id": enc(&asserted.credential_id),
        "authenticatorData": enc(&asserted.auth_data),
        "signature": enc(&asserted.signature),
        "userHandle": if asserted.user_handle.is_empty() { Value::Null } else { Value::String(enc(&asserted.user_handle)) },
        "clientDataJSON": enc(client_data_json.as_bytes()),
    }))
}
