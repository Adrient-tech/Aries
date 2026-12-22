//! The sync engine: change tracking, merge rules and the schedule.
//!
//! One round per collection is: pull what changed on the server, merge it
//! into the local store, then push what changed locally.
//!
//! Merge rules (per record, last writer wins):
//! - Each uploaded record carries the time of the user's last edit (`t`).
//! - A remote record replaces the local one unless the local one was edited
//!   since the last sync AND is newer; then the local one is kept and sent on
//!   top of the remote version.
//! - Uploads carry `base_version`. If another device wrote in between, the
//!   server answers with a conflict; the round pulls again, applies the rules
//!   above and retries (up to 3 times).
//! - Edit beats delete on either side (a deleted record has no time).
//!
//! Schedule: a background thread runs a round at start, 5 seconds after a
//! store calls [`notify_changed`], on [`SyncManager::sync_now`], and every
//! 5 minutes. It never touches the UI.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::client::now_unix;
use crate::source::{LocalRecord, RemoteChange, SyncSource, source_for};
use crate::state::{Entry, State};
use crate::vault::{Vault, VaultKind};
use crate::{ChainKeys, DATA_TYPES, DEFAULT_SERVER, DeviceInfo, SyncClient, SyncCode, SyncError, Upload};

const INTERVAL: Duration = Duration::from_secs(5 * 60);
const DEBOUNCE: Duration = Duration::from_secs(5);
const PAGE: u32 = 500;
/// Raw ciphertext bytes per upload batch (the server accepts 8 MB of JSON).
const BATCH_BYTES: usize = 3 * 1024 * 1024;
const MAX_ATTEMPTS: usize = 3;

/// The decrypted content of one record.
#[derive(Serialize, Deserialize)]
struct Payload {
    id: String,
    t: u64,
    v: Value,
}

/// What a round did. Shown in the UI and logged.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Report {
    pub pulled: usize,
    pub pushed: usize,
    pub deleted: usize,
    pub conflicts: usize,
    /// Records skipped (could not be read, or too large for the server).
    pub skipped: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct TypeView {
    pub id: &'static str,
    pub label: &'static str,
    pub enabled: bool,
    /// A store for this data type is registered in this build.
    pub available: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SyncView {
    pub connected: bool,
    /// This device was removed from the chain (or the chain was deleted).
    pub removed: bool,
    /// Short public chain id, for matching devices by eye.
    pub chain: Option<String>,
    pub device_id: String,
    pub device_name: String,
    pub server: String,
    pub syncing: bool,
    pub last_sync_unix: Option<u64>,
    pub last_error: Option<String>,
    /// "keyring" or "file".
    pub code_storage: Option<String>,
    pub types: Vec<TypeView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub app_version: String,
    pub last_seen: Option<String>,
    pub current: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct CodeView {
    pub words: String,
    pub qr_svg: String,
    pub qr_expires_in: u64,
}

struct Wake {
    now: bool,
    dirty_at: Option<Instant>,
    /// Bumped to retire the running thread.
    generation: u64,
    running: bool,
}

struct Inner {
    dir: PathBuf,
    vault: Vault,
    state: Mutex<State>,
    client: Mutex<Option<Arc<SyncClient>>>,
    /// Held for the length of a round.
    round: Mutex<()>,
    wake: Mutex<Wake>,
    cv: Condvar,
    syncing: AtomicBool,
}

#[derive(Clone)]
pub struct SyncManager {
    inner: Arc<Inner>,
}

static MANAGER: OnceLock<SyncManager> = OnceLock::new();

/// Starts the engine for this profile. `dir` is the sync folder
/// (for example `~/.config/aries/sync`). Safe to call more than once; the
/// first call wins. If this device already joined a chain, syncing resumes.
pub fn init(dir: PathBuf) -> &'static SyncManager {
    MANAGER.get_or_init(|| {
        let manager = SyncManager::open(dir);
        manager.resume();
        manager
    })
}

/// The engine, once [`init`] ran.
pub fn manager() -> Option<&'static SyncManager> {
    MANAGER.get()
}

/// Stores call this after a local edit so it syncs within seconds.
pub fn notify_changed() {
    if let Some(m) = manager() {
        m.notify_changed();
    }
}

impl SyncManager {
    fn open(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let mut state = State::load(&dir);
        if state.device_name.is_empty() {
            let host = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
            let host = host.trim();
            state.device_name = if host.is_empty() { "Aries on Linux".to_owned() } else { format!("Aries on {host}") };
            state.save(&dir);
        }
        Self {
            inner: Arc::new(Inner {
                vault: Vault::new(&dir),
                dir,
                state: Mutex::new(state),
                client: Mutex::new(None),
                round: Mutex::new(()),
                wake: Mutex::new(Wake { now: false, dirty_at: None, generation: 0, running: false }),
                cv: Condvar::new(),
                syncing: AtomicBool::new(false),
            }),
        }
    }

    /// Picks up an existing chain from the saved state and the vault.
    fn resume(&self) {
        let (chain, removed) = {
            let s = self.inner.state.lock();
            (s.chain.clone(), s.removed)
        };
        if chain.is_none() || removed {
            return;
        }
        let Some(words) = self.inner.vault.load() else {
            let mut s = self.inner.state.lock();
            s.forget_chain();
            s.last_error = Some("The sync code is no longer stored on this computer. Join the chain again.".into());
            s.save(&self.inner.dir);
            return;
        };
        match SyncCode::from_words(&words).and_then(|code| self.make_client(&code)) {
            Ok(client) => {
                *self.inner.client.lock() = Some(client);
                self.spawn_thread();
            }
            Err(e) => {
                let mut s = self.inner.state.lock();
                s.last_error = Some(e.to_string());
                s.save(&self.inner.dir);
            }
        }
    }

    fn make_client(&self, code: &SyncCode) -> Result<Arc<SyncClient>, SyncError> {
        let (server, device_id) = {
            let s = self.inner.state.lock();
            (s.server.clone().unwrap_or_else(|| DEFAULT_SERVER.to_owned()), s.device_id.clone())
        };
        Ok(Arc::new(SyncClient::new(&server, ChainKeys::derive(code), device_id)?))
    }

    // ------------------------------------------------------------------
    // Joining and leaving

    /// Makes a new sync code and starts a chain with this device.
    pub fn start_chain(&self) -> Result<CodeView, SyncError> {
        let code = SyncCode::generate();
        self.connect(&code, false)?;
        self.code_view(&code)
    }

    /// Joins with the 24 words.
    pub fn join_words(&self, words: &str) -> Result<(), SyncError> {
        self.connect(&SyncCode::from_words(words)?, true)
    }

    /// Joins with the text of a scanned QR code (valid for 10 minutes).
    pub fn join_qr(&self, payload: &str) -> Result<(), SyncError> {
        self.connect(&SyncCode::from_qr_payload(payload, now_unix())?, true)
    }

    fn connect(&self, code: &SyncCode, must_exist: bool) -> Result<(), SyncError> {
        let client = self.make_client(code)?;
        if must_exist {
            // A wrong but well-formed code would otherwise start an empty chain.
            match client.status() {
                Ok(_) => {}
                Err(SyncError::Server { status: 403, .. }) => {} // chain exists, this device is new
                Err(SyncError::Server { status: 404, .. }) => {
                    return Err(SyncError::BadCode("no sync chain exists for this code"));
                }
                Err(e) => return Err(e),
            }
        }
        let info = {
            let s = self.inner.state.lock();
            DeviceInfo { name: s.device_name.clone(), platform: "Linux".into(), app_version: env!("CARGO_PKG_VERSION").into() }
        };
        let status = client.register(&info)?;
        let kind = self.inner.vault.save(&code.words()).map_err(|_| SyncError::Config("could not store the sync code on this computer"))?;

        self.retire_thread();
        {
            let mut s = self.inner.state.lock();
            if s.chain.as_deref() != Some(status.chain.as_str()) {
                s.forget_chain();
            }
            s.chain = Some(status.chain);
            s.removed = false;
            s.last_error = None;
            s.vault = Some(if kind == VaultKind::Keyring { "keyring" } else { "file" }.to_owned());
            s.save(&self.inner.dir);
        }
        *self.inner.client.lock() = Some(client);
        self.spawn_thread();
        self.sync_now();
        Ok(())
    }

    /// Stops syncing on this device and forgets the code. Other devices and the
    /// server copy stay as they are.
    pub fn leave(&self) {
        self.retire_thread();
        *self.inner.client.lock() = None;
        self.inner.vault.clear();
        let mut s = self.inner.state.lock();
        s.forget_chain();
        s.removed = false;
        s.last_error = None;
        s.save(&self.inner.dir);
    }

    /// Deletes the chain and every record from the server; all devices stop.
    pub fn destroy_chain(&self) -> Result<(), SyncError> {
        let client = self.client()?;
        client.destroy_chain()?;
        self.leave();
        Ok(())
    }

    pub fn devices(&self) -> Result<Vec<DeviceView>, SyncError> {
        let client = self.client()?;
        let me = client.device_id().to_owned();
        Ok(client
            .devices()?
            .into_iter()
            .map(|d| DeviceView {
                current: d.device_id == me,
                id: d.device_id,
                name: d.name.unwrap_or_else(|| "Aries device".into()),
                platform: d.platform.unwrap_or_default(),
                app_version: d.app_version.unwrap_or_default(),
                last_seen: d.last_seen_at,
            })
            .collect())
    }

    pub fn remove_device(&self, device_id: &str) -> Result<bool, SyncError> {
        let client = self.client()?;
        if device_id == client.device_id() {
            return Err(SyncError::Config("use Leave to remove this device"));
        }
        client.remove_device(device_id)
    }

    /// The words and a fresh QR code of the chain this device is in (so another
    /// device can join). Reads the code back from the keyring.
    pub fn show_code(&self) -> Result<CodeView, SyncError> {
        let words = self.inner.vault.load().ok_or(SyncError::Config("the sync code is not stored on this computer"))?;
        self.code_view(&SyncCode::from_words(&words)?)
    }

    fn code_view(&self, code: &SyncCode) -> Result<CodeView, SyncError> {
        Ok(CodeView {
            words: code.words().to_string(),
            qr_svg: code.qr_svg(now_unix())?.to_string(),
            qr_expires_in: crate::QR_LIFETIME_SECS,
        })
    }

    fn client(&self) -> Result<Arc<SyncClient>, SyncError> {
        self.inner.client.lock().clone().ok_or(SyncError::Config("this device is not syncing"))
    }

    // ------------------------------------------------------------------
    // Settings and state for the UI

    pub fn set_enabled(&self, collection: &str, on: bool) -> bool {
        if !DATA_TYPES.iter().any(|t| t.id == collection) {
            return false;
        }
        {
            let mut s = self.inner.state.lock();
            s.enabled.insert(collection.to_owned(), on);
            // Turning a type on again reads the server from the start for it.
            if on {
                s.cursors.remove(collection);
            }
            s.save(&self.inner.dir);
        }
        if on {
            self.sync_now();
        }
        true
    }

    pub fn set_device_name(&self, name: &str) {
        let name: String = name.trim().chars().take(80).collect();
        if name.is_empty() {
            return;
        }
        let mut s = self.inner.state.lock();
        s.device_name = name;
        s.save(&self.inner.dir);
    }

    pub fn view(&self) -> SyncView {
        let s = self.inner.state.lock();
        let have = crate::source::available_collections();
        SyncView {
            connected: s.chain.is_some() && !s.removed && self.inner.client.lock().is_some(),
            removed: s.removed,
            chain: s.chain.as_ref().map(|c| c.chars().take(12).collect()),
            device_id: s.device_id.clone(),
            device_name: s.device_name.clone(),
            server: s.server.clone().unwrap_or_else(|| DEFAULT_SERVER.to_owned()),
            syncing: self.inner.syncing.load(Ordering::Relaxed),
            last_sync_unix: s.last_sync_unix,
            last_error: s.last_error.clone(),
            code_storage: s.vault.clone(),
            types: DATA_TYPES
                .iter()
                .map(|t| TypeView { id: t.id, label: t.label, enabled: s.is_enabled(t.id), available: have.contains(&t.id) })
                .collect(),
        }
    }

    // ------------------------------------------------------------------
    // Schedule

    /// Asks for a round soon (after a short wait so a burst of edits is one round).
    pub fn notify_changed(&self) {
        let mut w = self.inner.wake.lock();
        if w.running && w.dirty_at.is_none() {
            w.dirty_at = Some(Instant::now());
            self.inner.cv.notify_all();
        }
    }

    /// Asks for a round right now (does not wait for it).
    pub fn sync_now(&self) {
        let mut w = self.inner.wake.lock();
        if w.running {
            w.now = true;
            self.inner.cv.notify_all();
        }
    }

    /// Runs a round on the calling thread and waits for it. For "Sync now" buttons
    /// that want to show the result.
    pub fn sync_now_blocking(&self) -> Result<Report, SyncError> {
        self.run_round()
    }

    fn spawn_thread(&self) {
        let generation = {
            let mut w = self.inner.wake.lock();
            w.generation += 1;
            w.running = true;
            w.now = false;
            w.dirty_at = None;
            w.generation
        };
        let inner = self.inner.clone();
        let manager = Self { inner };
        let spawned = std::thread::Builder::new().name("aries-sync".into()).spawn(move || manager.thread_main(generation));
        if spawned.is_err() {
            self.inner.wake.lock().running = false;
        }
    }

    /// Makes the running thread (if any) exit at its next wake.
    fn retire_thread(&self) {
        let mut w = self.inner.wake.lock();
        w.generation += 1;
        w.running = false;
        self.inner.cv.notify_all();
    }

    fn thread_main(&self, generation: u64) {
        let mut next_periodic = Instant::now();
        loop {
            let mut w = self.inner.wake.lock();
            // Wait for a reason to run.
            loop {
                if w.generation != generation {
                    return;
                }
                let now = Instant::now();
                if w.now {
                    w.now = false;
                    break;
                }
                if let Some(t) = w.dirty_at
                    && now >= t + DEBOUNCE
                {
                    w.dirty_at = None;
                    break;
                }
                if now >= next_periodic {
                    break;
                }
                let mut wait = next_periodic - now;
                if let Some(t) = w.dirty_at {
                    wait = wait.min((t + DEBOUNCE).saturating_duration_since(now));
                }
                self.inner.cv.wait_for(&mut w, wait.max(Duration::from_millis(20)));
            }
            drop(w);
            let _ = self.run_round();
            next_periodic = Instant::now() + INTERVAL;
        }
    }

    /// One full round with bookkeeping (status, errors, removed-device handling).
    fn run_round(&self) -> Result<Report, SyncError> {
        let _round = self.inner.round.lock();
        self.inner.syncing.store(true, Ordering::Relaxed);
        let result = self.round();
        self.inner.syncing.store(false, Ordering::Relaxed);
        let mut gone = false;
        {
            let mut s = self.inner.state.lock();
            match &result {
                Ok(_) => {
                    s.last_sync_unix = Some(now_unix());
                    s.last_error = None;
                }
                Err(e) => {
                    s.last_error = Some(e.to_string());
                    if let SyncError::Server { status, code } = e
                        && matches!(
                            (*status, code.as_str()),
                            (403, "device_removed") | (403, "unknown_device") | (403, "chain_disabled") | (404, "unknown_chain")
                        )
                    {
                        s.removed = true;
                        s.last_error = Some("This device was removed from the sync chain, or the chain was deleted.".into());
                        gone = true;
                    }
                }
            }
            s.save(&self.inner.dir);
        }
        if gone {
            self.retire_thread();
            *self.inner.client.lock() = None;
            self.inner.vault.clear();
        }
        result
    }

    // ------------------------------------------------------------------
    // One round

    fn round(&self) -> Result<Report, SyncError> {
        let client = self.client()?;
        let status = client.status()?;
        let mut report = Report::default();
        let mut idle_skip = {
            let s = self.inner.state.lock();
            status.version == s.seen_version
        };
        for _attempt in 0..MAX_ATTEMPTS {
            let wanted: Vec<&'static str> = {
                let s = self.inner.state.lock();
                DATA_TYPES.iter().filter(|t| s.is_enabled(t.id)).map(|t| t.id).collect()
            };
            let mut conflicts = 0;
            for c in wanted {
                let Some(source) = source_for(c) else { continue };
                let has_cursor = self.inner.state.lock().cursors.contains_key(c);
                if !(idle_skip && has_cursor) {
                    self.pull(&client, c, source.as_ref(), &mut report)?;
                }
                conflicts += self.push(&client, c, source.as_ref(), &status, &mut report)?;
            }
            idle_skip = false;
            if conflicts == 0 {
                break;
            }
            report.conflicts += conflicts;
        }
        let mut s = self.inner.state.lock();
        s.seen_version = status.version;
        s.save(&self.inner.dir);
        Ok(report)
    }

    fn pull(&self, client: &SyncClient, c: &'static str, source: &dyn SyncSource, report: &mut Report) -> Result<(), SyncError> {
        let keys = client.keys();
        let mut local: HashMap<String, (LocalRecord, String)> = source
            .snapshot()
            .map_err(SyncError::Store)?
            .into_iter()
            .map(|r| {
                let h = hash_value(&r.value);
                (r.id.clone(), (r, h))
            })
            .collect();
        let (mut entries, mut tombs, mut since) = {
            let s = self.inner.state.lock();
            (
                s.records.get(c).cloned().unwrap_or_default(),
                s.tombstones.get(c).cloned().unwrap_or_default(),
                s.cursors.get(c).copied().unwrap_or(0),
            )
        };
        let mut by_key: HashMap<String, String> = entries.iter().map(|(id, e)| (e.key.clone(), id.clone())).collect();

        loop {
            let page = client.changes(since, PAGE, Some(c))?;
            let mut apply: Vec<RemoteChange> = Vec::new();

            for r in &page.records {
                let known_id = by_key.get(&r.key).cloned();
                if let Some(id) = &known_id
                    && entries.get(id).is_some_and(|e| e.base_version >= r.version)
                {
                    continue; // our own write coming back
                }
                if known_id.is_none() && tombs.get(&r.key).is_some_and(|v| *v >= r.version) {
                    continue;
                }

                if r.deleted {
                    let Some(id) = known_id else {
                        tombs.insert(r.key.clone(), r.version);
                        continue;
                    };
                    let entry_hash = entries.get(&id).map(|e| e.hash.clone()).unwrap_or_default();
                    let edited_here = local.get(&id).is_some_and(|(_, h)| *h != entry_hash);
                    if edited_here {
                        // Edit beats delete: keep it and send it on top of the tombstone.
                        entries.insert(id, Entry { key: r.key.clone(), hash: String::new(), base_version: r.version });
                    } else {
                        entries.remove(&id);
                        by_key.remove(&r.key);
                        local.remove(&id);
                        tombs.insert(r.key.clone(), r.version);
                        apply.push(RemoteChange::Delete { id });
                    }
                    continue;
                }

                let sealed = match r.ciphertext() {
                    Some(bytes) => bytes,
                    None if r.blob => client.get_blob(c, &r.key)?,
                    None => continue,
                };
                let payload = keys
                    .open(c, &r.key, &sealed)
                    .ok()
                    .and_then(|plain| serde_json::from_slice::<Payload>(&plain).ok());
                let Some(payload) = payload else {
                    report.skipped += 1; // damaged or from a newer format: do not block the rest
                    continue;
                };
                let remote_hash = hash_value(&payload.v);
                let synced_hash = known_id.as_ref().and_then(|id| entries.get(id)).map(|e| e.hash.clone()).unwrap_or_default();
                let remote_entry = Entry { key: r.key.clone(), hash: remote_hash.clone(), base_version: r.version };

                if let Some((rec, hash)) = local.get(&payload.id) {
                    if *hash == remote_hash {
                        by_key.insert(r.key.clone(), payload.id.clone());
                        entries.insert(payload.id.clone(), remote_entry);
                        tombs.remove(&r.key);
                        continue;
                    }
                    let edited_here = *hash != synced_hash;
                    if edited_here && rec.modified_ms > payload.t {
                        // Local edit is newer: keep it, mark it unsent so push uploads it.
                        by_key.insert(r.key.clone(), payload.id.clone());
                        entries.insert(payload.id.clone(), Entry { key: r.key.clone(), hash: String::new(), base_version: r.version });
                        tombs.remove(&r.key);
                        continue;
                    }
                }
                let record = LocalRecord { id: payload.id.clone(), modified_ms: payload.t, value: payload.v };
                local.insert(payload.id.clone(), (record.clone(), remote_hash));
                by_key.insert(r.key.clone(), payload.id.clone());
                entries.insert(payload.id.clone(), remote_entry);
                tombs.remove(&r.key);
                apply.push(RemoteChange::Upsert(record));
            }

            if !apply.is_empty() {
                source.apply(&apply).map_err(SyncError::Store)?;
                report.pulled += apply.len();
            }
            since = page.next.max(since);
            {
                let mut s = self.inner.state.lock();
                s.records.insert(c.to_owned(), entries.clone());
                s.tombstones.insert(c.to_owned(), tombs.clone());
                s.cursors.insert(c.to_owned(), since);
                s.save(&self.inner.dir);
            }
            if !page.more {
                return Ok(());
            }
        }
    }

    /// Sends local changes. Returns how many records the server refused because
    /// another device wrote first.
    fn push(
        &self,
        client: &SyncClient,
        c: &'static str,
        source: &dyn SyncSource,
        status: &crate::Status,
        report: &mut Report,
    ) -> Result<usize, SyncError> {
        let keys = client.keys();
        let local = source.snapshot().map_err(SyncError::Store)?;
        let (mut entries, mut tombs) = {
            let s = self.inner.state.lock();
            (s.records.get(c).cloned().unwrap_or_default(), s.tombstones.get(c).cloned().unwrap_or_default())
        };

        struct Pending {
            id: String,
            key: String,
            hash: String,
            sealed: Option<Vec<u8>>,
            base: u64,
        }
        let mut pending: Vec<Pending> = Vec::new();
        let mut present: std::collections::HashSet<&str> = std::collections::HashSet::with_capacity(local.len());
        let max_record = usize::try_from(status.max_record_bytes).unwrap_or(usize::MAX);

        for rec in &local {
            present.insert(rec.id.as_str());
            let hash = hash_value(&rec.value);
            let entry = entries.get(&rec.id);
            if entry.is_some_and(|e| e.hash == hash) {
                continue;
            }
            let key = entry.map_or_else(|| keys.record_key(c, &rec.id), |e| e.key.clone());
            let base = entry.map_or_else(|| tombs.get(&key).copied().unwrap_or(0), |e| e.base_version);
            let plain = serde_json::to_vec(&Payload { id: rec.id.clone(), t: rec.modified_ms, v: rec.value.clone() })?;
            let sealed = keys.seal(c, &key, &plain)?;
            if sealed.len() > max_record {
                report.skipped += 1;
                continue;
            }
            pending.push(Pending { id: rec.id.clone(), key, hash, sealed: Some(sealed), base });
        }
        for (id, e) in &entries {
            if !present.contains(id.as_str()) {
                pending.push(Pending { id: id.clone(), key: e.key.clone(), hash: String::new(), sealed: None, base: e.base_version });
            }
        }
        if pending.is_empty() {
            return Ok(0);
        }

        let mut conflicts = 0;
        // Apply the server's answer for one record.
        let settle = |p: &Pending, version: u64, entries: &mut BTreeMap<String, Entry>, tombs: &mut BTreeMap<String, u64>, report: &mut Report| {
            if p.sealed.is_some() {
                entries.insert(p.id.clone(), Entry { key: p.key.clone(), hash: p.hash.clone(), base_version: version });
                tombs.remove(&p.key);
                report.pushed += 1;
            } else {
                entries.remove(&p.id);
                tombs.insert(p.key.clone(), version);
                report.deleted += 1;
            }
        };

        let mut i = 0;
        while i < pending.len() {
            // Large record: its own request.
            if pending[i].sealed.as_ref().is_some_and(|s| s.len() > status.inline_max) {
                let p = &pending[i];
                let result = client.put_blob(c, &p.key, p.sealed.as_deref().unwrap_or_default(), Some(p.base))?;
                if result.conflicts.is_empty() {
                    let version = result.applied.first().map_or(result.version, |a| a.version);
                    settle(p, version, &mut entries, &mut tombs, report);
                } else {
                    conflicts += 1;
                }
                i += 1;
                continue;
            }
            // A batch of small ones.
            let mut j = i;
            let mut bytes = 0usize;
            while j < pending.len()
                && j - i < status.max_batch.max(1)
                && !pending[j].sealed.as_ref().is_some_and(|s| s.len() > status.inline_max)
                && bytes + pending[j].sealed.as_ref().map_or(0, Vec::len) <= BATCH_BYTES.max(1)
            {
                bytes += pending[j].sealed.as_ref().map_or(0, Vec::len);
                j += 1;
            }
            if j == i {
                j = i + 1; // a single record larger than the batch budget still goes alone
            }
            let batch = &pending[i..j];
            let uploads: Vec<Upload> = batch
                .iter()
                .map(|p| Upload { collection: c.to_owned(), key: p.key.clone(), ciphertext: p.sealed.clone(), base_version: Some(p.base) })
                .collect();
            let result = client.put(&uploads)?;
            let versions: HashMap<&str, u64> = result.applied.iter().map(|a| (a.key.as_str(), a.version)).collect();
            for p in batch {
                match versions.get(p.key.as_str()) {
                    Some(v) => settle(p, *v, &mut entries, &mut tombs, report),
                    None => conflicts += 1,
                }
            }
            i = j;

            let mut s = self.inner.state.lock();
            s.records.insert(c.to_owned(), entries.clone());
            s.tombstones.insert(c.to_owned(), tombs.clone());
            s.save(&self.inner.dir);
        }

        let mut s = self.inner.state.lock();
        s.records.insert(c.to_owned(), entries);
        s.tombstones.insert(c.to_owned(), tombs);
        s.save(&self.inner.dir);
        Ok(conflicts)
    }
}

/// Hash of a record value, used to tell whether it changed since the last sync.
fn hash_value(value: &Value) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_values_hash_equal() {
        let a = serde_json::json!({"title": "A", "url": "https://adrient.com/"});
        let b: Value = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
        assert_eq!(hash_value(&a), hash_value(&b));
        assert_ne!(hash_value(&a), hash_value(&serde_json::json!({"title": "B"})));
    }

    #[test]
    fn data_types_match_server_collections() {
        // The server refuses any other collection name.
        let allowed = [
            "bookmarks", "history", "passwords", "passkeys", "autofill", "settings", "search_engines", "tabs", "reading_list",
            "extensions", "notes", "tasks",
        ];
        for t in DATA_TYPES {
            assert!(allowed.contains(&t.id), "{}", t.id);
        }
        assert_eq!(DATA_TYPES.len(), allowed.len());
    }
}
