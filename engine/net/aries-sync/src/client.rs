//! Blocking client for the Aries Sync API (`https://adrient.com/aries-sync/v1`).
//! Run it on a background thread; it never touches the page or UI threads.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use curl::easy::{Easy, List};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ChainKeys, SyncError};

pub const DEFAULT_SERVER: &str = "https://adrient.com/aries-sync/v1";

#[derive(Clone, Debug, Serialize)]
pub struct DeviceInfo {
    pub name: String,
    pub platform: String,
    pub app_version: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Device {
    pub device_id: String,
    pub name: Option<String>,
    pub platform: Option<String>,
    pub app_version: Option<String>,
    pub created_at: Option<String>,
    pub last_seen_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Status {
    pub chain: String,
    pub version: u64,
    pub records: u64,
    pub bytes_used: u64,
    pub quota_bytes: u64,
    pub max_record_bytes: u64,
    pub max_batch: usize,
    pub inline_max: usize,
    pub collections: Vec<String>,
    pub devices: Vec<Device>,
    pub server_time: i64,
}

/// One record as stored on the server (still encrypted).
#[derive(Clone, Debug, Deserialize)]
pub struct RemoteRecord {
    pub collection: String,
    pub key: String,
    pub version: u64,
    pub deleted: bool,
    pub size: u64,
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub blob: bool,
}

impl RemoteRecord {
    /// Inline ciphertext, if the server sent it in the change list.
    pub fn ciphertext(&self) -> Option<Vec<u8>> {
        self.data.as_deref().and_then(|d| B64.decode(d).ok())
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Changes {
    pub records: Vec<RemoteRecord>,
    pub next: u64,
    pub more: bool,
}

/// An upload: `ciphertext` is `None` for a delete.
#[derive(Clone, Debug)]
pub struct Upload {
    pub collection: String,
    pub key: String,
    pub ciphertext: Option<Vec<u8>>,
    /// Version the device last saw; the server refuses the write on mismatch.
    pub base_version: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Applied {
    pub collection: String,
    pub key: String,
    pub version: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PutResult {
    pub version: u64,
    pub applied: Vec<Applied>,
    pub conflicts: Vec<Applied>,
}

pub struct SyncClient {
    base: String,
    path_prefix: String,
    keys: ChainKeys,
    device_id: String,
    clock_offset: AtomicI64,
}

struct Response {
    status: u32,
    body: Vec<u8>,
}

impl SyncClient {
    /// `device_id` is a random id the browser stores once per profile
    /// (see [`new_device_id`]).
    pub fn new(server: &str, keys: ChainKeys, device_id: String) -> Result<Self, SyncError> {
        let base = server.trim_end_matches('/').to_owned();
        let after_scheme = base
            .strip_prefix("https://")
            .or_else(|| base.strip_prefix("http://"))
            .ok_or(SyncError::Config("sync server must be an http(s) URL"))?;
        let path_prefix = after_scheme.find('/').map_or(String::new(), |i| after_scheme[i..].to_owned());
        Ok(Self { base, path_prefix, keys, device_id, clock_offset: AtomicI64::new(0) })
    }

    pub fn keys(&self) -> &ChainKeys {
        &self.keys
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn ping(&self) -> Result<bool, SyncError> {
        let r = self.raw("GET", "/ping", None, &[], false)?;
        Ok(r.status == 200)
    }

    /// Joins (or creates) the chain for this code and records this device.
    pub fn register(&self, device: &DeviceInfo) -> Result<Status, SyncError> {
        let body = serde_json::to_vec(&serde_json::json!({ "device": device }))?;
        let key = B64.encode(self.keys.public_point());
        self.json("POST", "/register", Some(&body), &[("X-Aries-Key", key.as_str())])
    }

    pub fn status(&self) -> Result<Status, SyncError> {
        self.json("GET", "/status", None, &[])
    }

    pub fn devices(&self) -> Result<Vec<Device>, SyncError> {
        #[derive(Deserialize)]
        struct D {
            devices: Vec<Device>,
        }
        Ok(self.json::<D>("GET", "/devices", None, &[])?.devices)
    }

    pub fn remove_device(&self, device_id: &str) -> Result<bool, SyncError> {
        #[derive(Deserialize)]
        struct R {
            removed: bool,
        }
        Ok(self.json::<R>("DELETE", &format!("/devices/{device_id}"), None, &[])?.removed)
    }

    /// Records changed after `since`. Call again with `next` while `more` is true.
    pub fn changes(&self, since: u64, limit: u32, collection: Option<&str>) -> Result<Changes, SyncError> {
        let mut path = format!("/changes?since={since}&limit={limit}");
        if let Some(c) = collection {
            path.push_str("&collection=");
            path.push_str(c);
        }
        self.json("GET", &path, None, &[])
    }

    /// Uploads small records in one batch. Larger ones go through [`Self::put_blob`].
    pub fn put(&self, uploads: &[Upload]) -> Result<PutResult, SyncError> {
        let records: Vec<_> = uploads
            .iter()
            .map(|u| {
                let mut v = serde_json::json!({ "collection": u.collection, "key": u.key });
                match &u.ciphertext {
                    Some(c) => v["data"] = B64.encode(c).into(),
                    None => v["deleted"] = true.into(),
                }
                if let Some(b) = u.base_version {
                    v["base_version"] = b.into();
                }
                v
            })
            .collect();
        let body = serde_json::to_vec(&serde_json::json!({ "records": records }))?;
        self.json("POST", "/records", Some(&body), &[])
    }

    pub fn put_blob(&self, collection: &str, key: &str, ciphertext: &[u8], base_version: Option<u64>) -> Result<PutResult, SyncError> {
        let base = base_version.map(|b| b.to_string());
        let mut extra = vec![("Content-Type", "application/octet-stream")];
        if let Some(b) = &base {
            extra.push(("X-Aries-Base-Version", b.as_str()));
        }
        self.json("PUT", &format!("/blob/{collection}/{key}"), Some(ciphertext), &extra)
    }

    pub fn get_blob(&self, collection: &str, key: &str) -> Result<Vec<u8>, SyncError> {
        let r = self.signed("GET", &format!("/blob/{collection}/{key}"), None, &[])?;
        Ok(r.body)
    }

    /// Deletes the chain and every record on the server. Other devices stop syncing.
    pub fn destroy_chain(&self) -> Result<(), SyncError> {
        self.signed("DELETE", "/chain", None, &[]).map(|_| ())
    }

    // ------------------------------------------------------------------

    fn json<T: for<'de> Deserialize<'de>>(&self, method: &str, path: &str, body: Option<&[u8]>, extra: &[(&str, &str)]) -> Result<T, SyncError> {
        let r = self.signed(method, path, body, extra)?;
        Ok(serde_json::from_slice(&r.body)?)
    }

    /// Signed call; retries once after correcting the clock if the server says so.
    fn signed(&self, method: &str, path: &str, body: Option<&[u8]>, extra: &[(&str, &str)]) -> Result<Response, SyncError> {
        let mut retried = false;
        loop {
            let r = self.raw(method, path, body, extra, true)?;
            if r.status < 300 {
                return Ok(r);
            }
            let err: serde_json::Value = serde_json::from_slice(&r.body).unwrap_or_default();
            let code = err["error"].as_str().unwrap_or("http_error").to_owned();
            if code == "clock_skew" && !retried
                && let Some(server) = err["server_time"].as_i64()
            {
                self.clock_offset.store(server - now_unix() as i64, Ordering::Relaxed);
                retried = true;
                continue;
            }
            return Err(SyncError::Server { status: r.status, code });
        }
    }

    fn raw(&self, method: &str, path: &str, body: Option<&[u8]>, extra: &[(&str, &str)], sign: bool) -> Result<Response, SyncError> {
        let body = body.unwrap_or_default();
        let mut headers = List::new();
        headers.append("Accept: application/json")?;
        if !extra.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) && !body.is_empty() {
            headers.append("Content-Type: application/json")?;
        }
        headers.append("Expect:")?;
        for (k, v) in extra {
            headers.append(&format!("{k}: {v}"))?;
        }
        if sign {
            let time = (now_unix() as i64 + self.clock_offset.load(Ordering::Relaxed)).to_string();
            let mut nonce = [0u8; 16];
            rand::rngs::OsRng.fill_bytes(&mut nonce);
            let nonce = hex::encode(nonce);
            let uri = format!("{}{path}", self.path_prefix);
            let message = [
                "ARIES-SYNC-V1",
                method,
                &uri,
                &time,
                &nonce,
                self.keys.chain_id(),
                &self.device_id,
                &hex::encode(Sha256::digest(body)),
            ]
            .join("\n");
            let signature = B64.encode(self.keys.sign(message.as_bytes()));
            headers.append(&format!("X-Aries-Chain: {}", self.keys.chain_id()))?;
            headers.append(&format!("X-Aries-Device: {}", self.device_id))?;
            headers.append(&format!("X-Aries-Time: {time}"))?;
            headers.append(&format!("X-Aries-Nonce: {nonce}"))?;
            headers.append(&format!("X-Aries-Signature: {signature}"))?;
        }

        let mut easy = Easy::new();
        easy.url(&format!("{}{path}", self.base))?;
        easy.useragent(concat!("Aries-Sync/", env!("CARGO_PKG_VERSION")))?;
        easy.connect_timeout(Duration::from_secs(15))?;
        easy.timeout(Duration::from_secs(120))?;
        easy.custom_request(method)?;
        if !body.is_empty() || method == "POST" || method == "PUT" {
            easy.post(true)?;
            easy.post_fields_copy(body)?;
            if method != "POST" {
                easy.custom_request(method)?;
            }
        }
        easy.http_headers(headers)?;
        let mut out = Vec::new();
        {
            let mut t = easy.transfer();
            t.write_function(|data| {
                out.extend_from_slice(data);
                Ok(data.len())
            })?;
            t.perform()?;
        }
        Ok(Response { status: easy.response_code()?, body: out })
    }
}

/// A fresh random device id (22 URL-safe characters).
pub fn new_device_id() -> String {
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
