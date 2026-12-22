//! What this device remembers between rounds, saved as `state.json` in the
//! sync folder. It holds no secrets (the code lives in the [`crate::vault`]).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{DATA_TYPES, new_device_id};

/// What was last exchanged with the server for one record.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Entry {
    /// Opaque server key of the record.
    pub key: String,
    /// Hash of the value last synced. Empty means "changed here, not sent yet".
    pub hash: String,
    /// Server version this device last saw; sent as `base_version`.
    pub base_version: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Random id of this device, made once per profile and kept.
    pub device_id: String,
    pub device_name: String,
    pub server: Option<String>,
    /// Chain id (public) of the chain this device joined; `None` when not syncing.
    pub chain: Option<String>,
    /// Which data types the user turned on.
    pub enabled: BTreeMap<String, bool>,
    /// Per collection: the server version up to which changes were read.
    pub cursors: BTreeMap<String, u64>,
    /// Per collection, per natural id.
    pub records: BTreeMap<String, BTreeMap<String, Entry>>,
    /// Per collection: server keys of deleted records and the version of the
    /// deletion, so a record made again later is sent on top of it.
    #[serde(default)]
    pub tombstones: BTreeMap<String, BTreeMap<String, u64>>,
    /// Chain version seen at the end of the last full pull (skips idle rounds).
    pub seen_version: u64,
    pub last_sync_unix: Option<u64>,
    pub last_error: Option<String>,
    /// The server said this device was removed or the chain is gone.
    pub removed: bool,
    /// Where the code is stored: "keyring" or "file".
    pub vault: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            device_id: new_device_id(),
            device_name: String::new(),
            server: None,
            chain: None,
            enabled: DATA_TYPES.iter().map(|t| (t.id.to_owned(), t.default_on)).collect(),
            cursors: BTreeMap::new(),
            records: BTreeMap::new(),
            tombstones: BTreeMap::new(),
            seen_version: 0,
            last_sync_unix: None,
            last_error: None,
            removed: false,
            vault: None,
        }
    }
}

impl State {
    pub fn load(dir: &Path) -> Self {
        let mut state: State = std::fs::read(dir.join("state.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // A newer build may add data types.
        for t in DATA_TYPES {
            state.enabled.entry(t.id.to_owned()).or_insert(t.default_on);
        }
        state
    }

    pub fn save(&self, dir: &Path) {
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let _ = crate::vault::write_private(&dir.join("state.json"), &bytes);
        }
    }

    pub fn is_enabled(&self, collection: &str) -> bool {
        self.enabled.get(collection).copied().unwrap_or(false)
    }

    /// Forget everything about a chain (leaving it, or it was deleted).
    /// The device id and the data type choices stay.
    pub fn forget_chain(&mut self) {
        self.chain = None;
        self.cursors.clear();
        self.records.clear();
        self.tombstones.clear();
        self.seen_version = 0;
        self.last_sync_unix = None;
        self.vault = None;
    }
}
