//! Web Push client: the browser side of `PushManager.subscribe()`.
//!
//! Aries registers subscriptions with a push server it is configured to use
//! (the Adrient push server, built separately). Each subscription gets its own
//! P-256 key pair and a 16-byte auth secret (RFC 8291), kept in
//! `~/.config/aries/push-subscriptions.json`, so the server can encrypt
//! messages that only this browser can read.
//!
//! Push server contract (JSON over HTTPS):
//!
//! * `POST {server}/subscribe`
//!   request  `{ "origin", "scope", "applicationServerKey" (base64url, may be empty),
//!               "p256dh" (base64url, 65-byte uncompressed point), "auth" (base64url, 16 bytes) }`
//!   response `{ "endpoint": "https://..." }`
//! * `POST {server}/unsubscribe` with `{ "endpoint" }`, any 2xx is success.
//!
//! The server URL comes from `ARIES_PUSH_SERVER`, or `{"server": "..."}` in
//! `~/.config/aries/push.json`. With neither set, `subscribe` reports
//! `unavailable` instead of inventing an endpoint. Receiving and decrypting
//! messages (the `push` event in the service worker) is not part of this module.

use crate::{
    error::{Error, Result},
    paths::config_dir,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64URL};
use curl::easy::{Easy, List};
use p256::ecdsa::SigningKey;
use parking_lot::Mutex;
use rand::{RngCore, rngs::OsRng};
use serde_json::{Map, Value, json};
use std::time::Duration;

static STORE: Mutex<Option<Map<String, Value>>> = Mutex::new(None);

fn file() -> std::path::PathBuf {
    config_dir().join("push-subscriptions.json")
}

fn with_store<R>(f: impl FnOnce(&mut Map<String, Value>) -> R) -> R {
    let mut guard = STORE.lock();
    let map = guard.get_or_insert_with(|| {
        std::fs::read(file())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| if let Value::Object(map) = value { Some(map) } else { None })
            .unwrap_or_default()
    });
    f(map)
}

fn persist(map: &Map<String, Value>) -> Result<()> {
    std::fs::create_dir_all(config_dir())?;
    let path = file();
    std::fs::write(&path, serde_json::to_vec_pretty(map)?)?;
    // The file holds private keys.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn server_url() -> Option<String> {
    if let Ok(url) = std::env::var("ARIES_PUSH_SERVER")
        && !url.is_empty()
    {
        return Some(url.trim_end_matches('/').to_owned());
    }
    let bytes = std::fs::read(config_dir().join("push.json")).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("server").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| s.trim_end_matches('/').to_owned())
}

pub fn configured() -> bool {
    server_url().is_some()
}

fn post(url: &str, body: &Value) -> Result<Value> {
    let payload = serde_json::to_vec(body)?;
    let mut headers = List::new();
    headers.append("Content-Type: application/json").map_err(|e| Error::failed(e.to_string()))?;
    headers.append("Accept: application/json").map_err(|e| Error::failed(e.to_string()))?;
    headers.append("Expect:").map_err(|e| Error::failed(e.to_string()))?;
    let fail = |e: curl::Error| Error::failed(e.to_string());
    let mut easy = Easy::new();
    easy.url(url).map_err(fail)?;
    easy.useragent(concat!("Aries-Push/", env!("CARGO_PKG_VERSION"))).map_err(fail)?;
    easy.connect_timeout(Duration::from_secs(15)).map_err(fail)?;
    easy.timeout(Duration::from_secs(60)).map_err(fail)?;
    easy.post(true).map_err(fail)?;
    easy.post_fields_copy(&payload).map_err(fail)?;
    easy.http_headers(headers).map_err(fail)?;
    let mut out = Vec::new();
    {
        let mut transfer = easy.transfer();
        transfer
            .write_function(|data| {
                out.extend_from_slice(data);
                Ok(data.len())
            })
            .map_err(fail)?;
        transfer.perform().map_err(fail)?;
    }
    let status = easy.response_code().map_err(fail)?;
    if !(200..300).contains(&status) {
        return Err(Error::failed(format!("push server answered {status}")));
    }
    Ok(serde_json::from_slice(&out).unwrap_or(Value::Null))
}

fn key(origin: &str, scope: &str) -> String {
    format!("{origin}\n{scope}")
}

fn public_view(entry: &Value) -> Value {
    json!({
        "endpoint": entry["endpoint"],
        "expirationTime": null,
        "applicationServerKey": entry["applicationServerKey"],
        "p256dh": entry["p256dh"],
        "auth": entry["auth"],
    })
}

/// `args`: origin, scope, applicationServerKey (base64url or empty). Reuses an
/// existing subscription with the same key. Returns the public view.
pub fn subscribe(args: &Value) -> Result<Value> {
    let origin = args.get("origin").and_then(Value::as_str).ok_or_else(|| Error::invalid("missing origin"))?;
    let scope = args.get("scope").and_then(Value::as_str).unwrap_or(origin);
    let app_key = args.get("applicationServerKey").and_then(Value::as_str).unwrap_or("");
    if !app_key.is_empty() {
        // A VAPID public key is an uncompressed P-256 point.
        let raw = B64URL.decode(app_key.trim_end_matches('=')).map_err(|_| Error::invalid("applicationServerKey is not base64url"))?;
        if raw.len() != 65 || raw[0] != 4 {
            return Err(Error::invalid("applicationServerKey is not a valid P-256 public key"));
        }
    }
    let id = key(origin, scope);
    if let Some(existing) = with_store(|map| map.get(&id).cloned())
        && existing["applicationServerKey"].as_str().unwrap_or("") == app_key
    {
        return Ok(public_view(&existing));
    }
    let server = server_url().ok_or_else(|| {
        Error::unavailable("No push server is configured. Set ARIES_PUSH_SERVER or \"server\" in ~/.config/aries/push.json.")
    })?;

    // The same curve key serves ECDH for message encryption; ECDSA signing is not used here.
    let secret = SigningKey::random(&mut OsRng);
    let point = secret.verifying_key().to_encoded_point(false);
    let public = point.as_bytes();
    let mut auth = [0u8; 16];
    OsRng.fill_bytes(&mut auth);
    let p256dh = B64URL.encode(public);
    let auth = B64URL.encode(auth);

    let reply = post(
        &format!("{server}/subscribe"),
        &json!({ "origin": origin, "scope": scope, "applicationServerKey": app_key, "p256dh": p256dh, "auth": auth }),
    )?;
    let endpoint = reply.get("endpoint").and_then(Value::as_str).filter(|e| e.starts_with("https://")).ok_or_else(|| Error::failed("the push server returned no endpoint"))?;
    let entry = json!({
        "endpoint": endpoint,
        "applicationServerKey": app_key,
        "p256dh": p256dh,
        "auth": auth,
        "privateKey": B64URL.encode(secret.to_bytes().as_slice()),
    });
    with_store(|map| {
        map.insert(id, entry.clone());
        persist(map)
    })?;
    Ok(public_view(&entry))
}

/// `args`: origin, scope. Returns the subscription or null.
pub fn get(args: &Value) -> Result<Value> {
    let origin = args.get("origin").and_then(Value::as_str).ok_or_else(|| Error::invalid("missing origin"))?;
    let scope = args.get("scope").and_then(Value::as_str).unwrap_or(origin);
    Ok(with_store(|map| map.get(&key(origin, scope)).map(public_view)).unwrap_or(Value::Null))
}

/// `args`: origin, scope. Returns `true` when a subscription was removed.
pub fn unsubscribe(args: &Value) -> Result<Value> {
    let origin = args.get("origin").and_then(Value::as_str).ok_or_else(|| Error::invalid("missing origin"))?;
    let scope = args.get("scope").and_then(Value::as_str).unwrap_or(origin);
    let removed = with_store(|map| {
        let entry = map.remove(&key(origin, scope));
        if entry.is_some() {
            let _ = persist(map);
        }
        entry
    });
    let Some(entry) = removed else { return Ok(json!(false)) };
    if let (Some(server), Some(endpoint)) = (server_url(), entry["endpoint"].as_str()) {
        // Best effort: the local subscription is already gone.
        let _ = post(&format!("{server}/unsubscribe"), &json!({ "endpoint": endpoint }));
    }
    Ok(json!(true))
}
