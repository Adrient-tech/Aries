//! Permission and device chooser hook.
//!
//! Every device API asks here before it hands hardware to a page. The browser
//! window installs one [`DevicePermissionProvider`] (W15 builds the UI). Its
//! `decide` runs on a broker worker thread, never on the page thread, so it may
//! block until the user answers a prompt or picks a device in the chooser.
//! With no provider installed every request is denied.
//!
//! Grants are remembered per origin and device kind. They can be persisted with
//! [`set_grant_store`] and listed or revoked from the site settings page with
//! [`granted_devices`] and [`revoke`].

use crate::error::{DeviceError, Result};
use crate::util::lock;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeviceKind {
    Usb,
    Hid,
    Serial,
    Bluetooth,
    Midi,
    Xr,
    Gamepad,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Usb => "usb",
            DeviceKind::Hid => "hid",
            DeviceKind::Serial => "serial",
            DeviceKind::Bluetooth => "bluetooth",
            DeviceKind::Midi => "midi",
            DeviceKind::Xr => "xr",
            DeviceKind::Gamepad => "gamepad",
        }
    }

    pub fn from_str(text: &str) -> Option<Self> {
        Some(match text {
            "usb" => DeviceKind::Usb,
            "hid" => DeviceKind::Hid,
            "serial" => DeviceKind::Serial,
            "bluetooth" => DeviceKind::Bluetooth,
            "midi" => DeviceKind::Midi,
            "xr" => DeviceKind::Xr,
            "gamepad" => DeviceKind::Gamepad,
            _ => return None,
        })
    }
}

/// One device the user may pick in the chooser.
#[derive(Clone, Debug)]
pub struct DeviceCandidate {
    /// Stable key. The broker stores it in the grant.
    pub key: String,
    /// Name shown in the chooser.
    pub name: String,
    /// Second line, for example `USB 046d:c52b` or a serial port path.
    pub detail: String,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
}

/// What the UI receives.
#[derive(Clone, Debug)]
pub struct DeviceRequest {
    pub id: u64,
    /// ASCII origin of the requesting document, e.g. `https://example.com`.
    pub origin: String,
    pub kind: DeviceKind,
    /// Raw page options (filters, `sysex`, XR mode and features, ...).
    pub options: Value,
    /// Devices that match the page filters. Empty for kinds without a
    /// chooser (MIDI, XR): the UI shows a plain allow or deny prompt.
    pub candidates: Vec<DeviceCandidate>,
}

#[derive(Clone, Debug)]
pub enum DeviceDecision {
    /// Allow these candidate keys. Chooser kinds expect exactly one key
    /// (Web Bluetooth, USB, HID and Serial may carry several for HID).
    /// Prompt-only kinds ignore the list.
    Grant(Vec<String>),
    Deny,
}

pub trait DevicePermissionProvider: Send + Sync {
    fn decide(&self, request: &DeviceRequest) -> DeviceDecision;
}

static PROVIDER: RwLock<Option<Arc<dyn DevicePermissionProvider>>> = RwLock::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn set_permission_provider(provider: Arc<dyn DevicePermissionProvider>) {
    *PROVIDER.write().unwrap_or_else(|p| p.into_inner()) = Some(provider);
}

// (origin, kind) -> keys
type GrantMap = BTreeMap<(String, DeviceKind), BTreeSet<String>>;
static GRANTS: Mutex<GrantMap> = Mutex::new(BTreeMap::new());
static STORE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Load remembered grants from `path` and save every later change to it.
pub fn set_grant_store(path: PathBuf) {
    if let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(Value::Object(origins)) = serde_json::from_str::<Value>(&text)
    {
        let mut grants = lock(&GRANTS);
        for (origin, kinds) in origins {
            let Some(kinds) = kinds.as_object() else { continue };
            for (kind, keys) in kinds {
                let Some(kind) = DeviceKind::from_str(kind) else { continue };
                let set = grants.entry((origin.clone(), kind)).or_default();
                for key in keys.as_array().into_iter().flatten().filter_map(Value::as_str) {
                    set.insert(key.to_owned());
                }
            }
        }
    }
    *lock(&STORE) = Some(path);
}

fn persist(grants: &GrantMap) {
    let Some(path) = lock(&STORE).clone() else { return };
    let mut origins = serde_json::Map::new();
    for ((origin, kind), keys) in grants {
        let entry = origins.entry(origin.clone()).or_insert_with(|| json!({}));
        entry[kind.as_str()] = json!(keys);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, Value::Object(origins).to_string());
}

pub fn is_granted(origin: &str, kind: DeviceKind, key: &str) -> bool {
    lock(&GRANTS)
        .get(&(origin.to_owned(), kind))
        .is_some_and(|keys| keys.contains(key))
}

pub(crate) fn grant(origin: &str, kind: DeviceKind, key: &str) {
    let mut grants = lock(&GRANTS);
    grants
        .entry((origin.to_owned(), kind))
        .or_default()
        .insert(key.to_owned());
    persist(&grants);
}

/// Every remembered grant for the site settings page.
pub fn granted_devices() -> Vec<(String, DeviceKind, String)> {
    let grants = lock(&GRANTS);
    grants
        .iter()
        .flat_map(|((origin, kind), keys)| {
            keys.iter().map(move |key| (origin.clone(), *kind, key.clone()))
        })
        .collect()
}

/// Remove one grant, or every grant of that kind when `key` is `None`.
pub fn revoke(origin: &str, kind: DeviceKind, key: Option<&str>) {
    let mut grants = lock(&GRANTS);
    let slot = (origin.to_owned(), kind);
    match key {
        Some(key) => {
            if let Some(keys) = grants.get_mut(&slot) {
                keys.remove(key);
            }
        }
        None => {
            grants.remove(&slot);
        }
    }
    persist(&grants);
}

/// Ask the provider. Returns the granted keys, or `NotAllowedError`.
/// Grants are recorded here so backends only have to check [`is_granted`].
pub(crate) fn request(
    origin: &str,
    kind: DeviceKind,
    options: Value,
    candidates: Vec<DeviceCandidate>,
) -> Result<Vec<String>> {
    let provider = PROVIDER.read().unwrap_or_else(|p| p.into_inner()).clone();
    let Some(provider) = provider else {
        return Err(DeviceError::not_allowed("no permission UI is available"));
    };
    let chooser = !candidates.is_empty();
    let request = DeviceRequest {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        origin: origin.to_owned(),
        kind,
        options,
        candidates,
    };
    match provider.decide(&request) {
        DeviceDecision::Deny => Err(DeviceError::not_allowed("the user denied the request")),
        DeviceDecision::Grant(keys) => {
            let keys: Vec<String> = if chooser {
                keys.into_iter()
                    .filter(|key| request.candidates.iter().any(|c| &c.key == key))
                    .collect()
            } else {
                keys
            };
            if chooser && keys.is_empty() {
                return Err(DeviceError::not_found("no device was selected"));
            }
            for key in &keys {
                grant(origin, kind, key);
            }
            Ok(keys)
        }
    }
}
