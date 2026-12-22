//! The password store: one encrypted vault behind a lock. Every change is
//! saved (sealed, atomically) before the call returns.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use parking_lot::Mutex;

use crate::keyring::{KeySource, VaultKey, load_key};
use crate::origin;
use crate::passkey::{self, Asserted, CreateRequest, Created};
use crate::records::*;
use crate::vault;
use crate::PasswordError;

const VAULT_FILE: &str = "vault.bin";

/// What saving a login did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Added(String),
    Updated(String),
    Unchanged(String),
}

/// What the browser should offer after a form was submitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveDecision {
    /// Nothing to ask: the user chose "never", saving is off, or it is saved already.
    Skip,
    /// A new login.
    New,
    /// Same site and user, different password; holds the saved login's id.
    Update(String),
}

/// Result of the weak / reused password audit.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Audit {
    /// Groups of login ids that share one password.
    pub reused: Vec<Vec<String>>,
    /// Login ids with an easy-to-guess password.
    pub weak: Vec<String>,
}

struct Inner {
    key: VaultKey,
    source: KeySource,
    data: VaultData,
}

pub struct PasswordStore {
    dir: PathBuf,
    inner: Mutex<Inner>,
}

/// Shared shape of the four syncable record kinds.
trait Rec: Clone + Default + serde::Serialize + serde::de::DeserializeOwned {
    fn id(&self) -> &str;
    fn modified(&self) -> u64;
    fn gone(&self) -> bool;
    fn tombstone(id: &str, modified_ms: u64) -> Self;
}

macro_rules! impl_rec {
    ($($t:ty),*) => {$(
        impl Rec for $t {
            fn id(&self) -> &str { &self.id }
            fn modified(&self) -> u64 { self.modified_ms }
            fn gone(&self) -> bool { self.deleted }
            fn tombstone(id: &str, modified_ms: u64) -> Self {
                let mut record = Self::default();
                record.id = id.to_owned();
                record.modified_ms = modified_ms;
                record.deleted = true;
                record
            }
        }
    )*};
}
impl_rec!(Login, Passkey, Address, Card);

/// Inserts or replaces by id.
fn upsert<T: Rec>(list: &mut Vec<T>, record: T) {
    match list.iter_mut().find(|item| item.id() == record.id()) {
        Some(slot) => *slot = record,
        None => list.push(record),
    }
}

/// Marks a record deleted (keeps a tombstone for sync).
fn remove<T: Rec>(list: &mut [T], id: &str) -> bool {
    match list.iter_mut().find(|item| item.id() == id && !item.gone()) {
        Some(slot) => {
            *slot = T::tombstone(id, now_ms());
            true
        }
        None => false,
    }
}

/// Applies a remote record when it is newer than the local one.
fn merge<T: Rec>(list: &mut Vec<T>, id: &str, deleted: bool, modified_ms: u64, json: &str) -> bool {
    if list.iter().any(|item| item.id() == id && item.modified() >= modified_ms) {
        return false;
    }
    let record = if deleted {
        T::tombstone(id, modified_ms)
    } else {
        match serde_json::from_str::<T>(json) {
            Ok(record) if record.id() == id => record,
            _ => return false,
        }
    };
    upsert(list, record);
    true
}

fn sync_record<T: Rec>(collection: &str, record: &T) -> SyncRecord {
    SyncRecord {
        collection: collection.to_owned(),
        key: record.id().to_owned(),
        deleted: record.gone(),
        modified_ms: record.modified(),
        json: serde_json::to_string(record).unwrap_or_default(),
    }
}

static CHANGE_HOOK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Called after every local edit is saved (the sync engine's wake-up). Set once.
pub fn set_change_hook(hook: fn()) {
    let _ = CHANGE_HOOK.set(hook);
}

fn changed() {
    if let Some(hook) = CHANGE_HOOK.get() {
        hook();
    }
}

/// The process-wide store, opened on first use in `dir` (later calls ignore
/// `dir`). Failing to open is not cached, so a later call can try again.
pub fn shared(dir: &Path) -> Result<&'static PasswordStore, PasswordError> {
    static GLOBAL: std::sync::OnceLock<PasswordStore> = std::sync::OnceLock::new();
    static OPENING: Mutex<()> = Mutex::new(());
    if let Some(store) = GLOBAL.get() {
        return Ok(store);
    }
    let _guard = OPENING.lock();
    if let Some(store) = GLOBAL.get() {
        return Ok(store);
    }
    let store = PasswordStore::open(dir)?;
    Ok(GLOBAL.get_or_init(|| store))
}

impl PasswordStore {
    /// Opens (or creates) the vault in `dir`.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, PasswordError> {
        let dir = dir.into();
        let path = dir.join(VAULT_FILE);
        let (key, source, data, fresh) = match fs::read(&path) {
            Ok(bytes) => {
                let (key, source) = load_key(&dir, false)?;
                let data = vault::open(&key, &bytes)?;
                (key, source, data, false)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let (key, source) = load_key(&dir, true)?;
                (key, source, VaultData { version: 1, ..Default::default() }, true)
            }
            Err(error) => return Err(PasswordError::io(error)),
        };
        let store = Self { dir, inner: Mutex::new(Inner { key, source, data }) };
        if fresh {
            store.save(&store.inner.lock())?;
        }
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn save(&self, inner: &Inner) -> Result<(), PasswordError> {
        let sealed = vault::seal(&inner.key, &inner.data)?;
        vault::write_atomic(&self.dir, VAULT_FILE, &sealed)
    }

    /// Runs `change` on the data, then saves. On a save failure the in-memory
    /// change stays, so the caller sees the error and can retry.
    fn edit<R>(&self, change: impl FnOnce(&mut VaultData) -> R) -> Result<R, PasswordError> {
        let result = {
            let mut inner = self.inner.lock();
            let result = change(&mut inner.data);
            self.save(&inner)?;
            result
        };
        changed();
        Ok(result)
    }

    pub fn key_source(&self) -> KeySource {
        self.inner.lock().source
    }

    // ---- settings ----------------------------------------------------

    pub fn settings(&self) -> AutofillSettings {
        self.inner.lock().data.settings.clone()
    }

    pub fn set_settings(
        &self,
        offer_save: Option<bool>,
        offer_fill: Option<bool>,
        autofill_addresses: Option<bool>,
        autofill_cards: Option<bool>,
    ) -> Result<AutofillSettings, PasswordError> {
        self.edit(|data| {
            let s = &mut data.settings;
            if let Some(v) = offer_save {
                s.offer_save = v;
            }
            if let Some(v) = offer_fill {
                s.offer_fill = v;
            }
            if let Some(v) = autofill_addresses {
                s.autofill_addresses = v;
            }
            if let Some(v) = autofill_cards {
                s.autofill_cards = v;
            }
            s.modified_ms = now_ms();
            s.clone()
        })
    }

    pub fn never_save(&self, origin: &str, never: bool) -> Result<(), PasswordError> {
        let origin = origin::origin_of(origin).ok_or_else(|| PasswordError::Invalid("not a web address".into()))?;
        self.edit(|data| {
            data.settings.never_save.retain(|o| *o != origin);
            if never {
                data.settings.never_save.push(origin);
            }
            data.settings.modified_ms = now_ms();
        })
    }

    // ---- logins --------------------------------------------------------

    fn summary(login: &Login) -> LoginSummary {
        LoginSummary {
            id: login.id.clone(),
            origin: login.origin.clone(),
            host: origin::host_of(&login.origin).unwrap_or_default(),
            username: login.username.clone(),
            note: login.note.clone(),
            created_ms: login.created_ms,
            modified_ms: login.modified_ms,
            last_used_ms: login.last_used_ms,
            times_used: login.times_used,
        }
    }

    /// All logins (no passwords), filtered by `query` (matches site, user, note).
    pub fn list_logins(&self, query: &str) -> Vec<LoginSummary> {
        let query = query.trim().to_lowercase();
        let inner = self.inner.lock();
        let mut out: Vec<LoginSummary> = inner
            .data
            .logins
            .iter()
            .filter(|l| !l.deleted)
            .filter(|l| {
                query.is_empty()
                    || l.origin.to_lowercase().contains(&query)
                    || l.username.to_lowercase().contains(&query)
                    || l.note.to_lowercase().contains(&query)
            })
            .map(Self::summary)
            .collect();
        out.sort_by(|a, b| a.host.cmp(&b.host).then_with(|| a.username.cmp(&b.username)));
        out
    }

    /// Logins that may be offered on the page at `url`, most recently used first.
    pub fn logins_for_page(&self, url: &str) -> Vec<LoginSummary> {
        let inner = self.inner.lock();
        let mut found: Vec<&Login> = inner
            .data
            .logins
            .iter()
            .filter(|l| !l.deleted && origin::matches(&l.origin, url))
            .collect();
        found.sort_by(|a, b| b.last_used_ms.cmp(&a.last_used_ms).then_with(|| a.username.cmp(&b.username)));
        found.into_iter().map(Self::summary).collect()
    }

    /// The saved password. Only call this when the user asked to see or fill it.
    pub fn login_password(&self, id: &str) -> Result<String, PasswordError> {
        self.inner
            .lock()
            .data
            .logins
            .iter()
            .find(|l| l.id == id && !l.deleted)
            .map(|l| l.password.clone())
            .ok_or(PasswordError::NotFound)
    }

    /// The username and password for filling a page, only if the login matches
    /// `page_url`; records the use.
    pub fn login_for_fill(&self, id: &str, page_url: &str) -> Result<(String, String), PasswordError> {
        let mut inner = self.inner.lock();
        let login = inner
            .data
            .logins
            .iter_mut()
            .find(|l| l.id == id && !l.deleted)
            .ok_or(PasswordError::NotFound)?;
        if !origin::matches(&login.origin, page_url) {
            return Err(PasswordError::Invalid("this login belongs to another site".into()));
        }
        login.last_used_ms = now_ms();
        login.times_used = login.times_used.saturating_add(1);
        let out = (login.username.clone(), login.password.clone());
        self.save(&inner)?;
        Ok(out)
    }

    /// What to ask the user after `username`/`password` were submitted on `page_url`.
    pub fn decide_save(&self, page_url: &str, username: &str, password: &str) -> SaveDecision {
        let Some(origin) = origin::origin_of(page_url) else {
            return SaveDecision::Skip;
        };
        let inner = self.inner.lock();
        if !inner.data.settings.offer_save || inner.data.settings.never_save.contains(&origin) || password.is_empty() {
            return SaveDecision::Skip;
        }
        let same_site = inner
            .data
            .logins
            .iter()
            .filter(|l| !l.deleted && origin::matches(&l.origin, page_url));
        let mut username_match = None;
        for login in same_site {
            if login.username == username {
                if login.password == password {
                    return SaveDecision::Skip;
                }
                username_match = Some(login.id.clone());
            }
        }
        match username_match {
            Some(id) => SaveDecision::Update(id),
            None => SaveDecision::New,
        }
    }

    /// Saves a login; same site and username replaces the password.
    pub fn save_login(&self, page_url: &str, username: &str, password: &str, note: &str) -> Result<SaveOutcome, PasswordError> {
        let origin = origin::origin_of(page_url).ok_or_else(|| PasswordError::Invalid("not a web address".into()))?;
        if password.is_empty() {
            return Err(PasswordError::Invalid("the password is empty".into()));
        }
        self.edit(|data| {
            let now = now_ms();
            if let Some(login) = data
                .logins
                .iter_mut()
                .find(|l| !l.deleted && l.origin == origin && l.username == username)
            {
                if login.password == password && (note.is_empty() || login.note == note) {
                    return SaveOutcome::Unchanged(login.id.clone());
                }
                login.password = password.to_owned();
                if !note.is_empty() {
                    login.note = note.to_owned();
                }
                login.modified_ms = now;
                return SaveOutcome::Updated(login.id.clone());
            }
            let id = new_id();
            data.logins.push(Login {
                id: id.clone(),
                origin,
                username: username.to_owned(),
                password: password.to_owned(),
                note: note.to_owned(),
                created_ms: now,
                modified_ms: now,
                last_used_ms: 0,
                times_used: 0,
                deleted: false,
            });
            SaveOutcome::Added(id)
        })
    }

    /// Edits a login; `None` fields stay as they are.
    pub fn update_login(&self, id: &str, username: Option<&str>, password: Option<&str>, note: Option<&str>) -> Result<(), PasswordError> {
        self.edit(|data| {
            let login = data
                .logins
                .iter_mut()
                .find(|l| l.id == id && !l.deleted)
                .ok_or(PasswordError::NotFound)?;
            if let Some(v) = username {
                login.username = v.to_owned();
            }
            if let Some(v) = password {
                if v.is_empty() {
                    return Err(PasswordError::Invalid("the password is empty".into()));
                }
                login.password = v.to_owned();
            }
            if let Some(v) = note {
                login.note = v.to_owned();
            }
            login.modified_ms = now_ms();
            Ok(())
        })?
    }

    pub fn delete_login(&self, id: &str) -> Result<(), PasswordError> {
        match self.edit(|data| remove(&mut data.logins, id))? {
            true => Ok(()),
            false => Err(PasswordError::NotFound),
        }
    }

    /// Adds many logins at once (imports). Skips ones already saved with the
    /// same site, username and password. Returns how many were added.
    pub fn import_logins(&self, items: &[(String, String, String)]) -> Result<usize, PasswordError> {
        self.edit(|data| {
            let mut added = 0;
            let now = now_ms();
            for (url, username, password) in items {
                let Some(origin) = origin::origin_of(url) else { continue };
                if password.is_empty() {
                    continue;
                }
                if data
                    .logins
                    .iter()
                    .any(|l| !l.deleted && l.origin == origin && l.username == *username && l.password == *password)
                {
                    continue;
                }
                data.logins.push(Login {
                    id: new_id(),
                    origin,
                    username: username.clone(),
                    password: password.clone(),
                    created_ms: now,
                    modified_ms: now,
                    ..Default::default()
                });
                added += 1;
            }
            added
        })
    }

    /// Finds weak and reused passwords. Local only; nothing leaves the device.
    pub fn audit(&self) -> Audit {
        let inner = self.inner.lock();
        let mut by_password: HashMap<&str, Vec<String>> = HashMap::new();
        let mut weak = Vec::new();
        for login in inner.data.logins.iter().filter(|l| !l.deleted) {
            by_password.entry(login.password.as_str()).or_default().push(login.id.clone());
            let classes = [
                login.password.bytes().any(|b| b.is_ascii_lowercase()),
                login.password.bytes().any(|b| b.is_ascii_uppercase()),
                login.password.bytes().any(|b| b.is_ascii_digit()),
                login.password.bytes().any(|b| !b.is_ascii_alphanumeric()),
            ]
            .iter()
            .filter(|c| **c)
            .count();
            if login.password.chars().count() < 8 || classes < 2 {
                weak.push(login.id.clone());
            }
        }
        let reused = by_password.into_values().filter(|ids| ids.len() > 1).collect();
        Audit { reused, weak }
    }

    /// Checks every saved password against Have I Been Pwned (k-anonymity).
    /// Returns `(login id, breach count)` for the breached ones. The lock is
    /// not held during the network calls.
    pub fn breach_check(&self) -> Result<Vec<(String, u64)>, PasswordError> {
        let pairs: Vec<(String, String)> = {
            let inner = self.inner.lock();
            inner
                .data
                .logins
                .iter()
                .filter(|l| !l.deleted)
                .map(|l| (l.id.clone(), l.password.clone()))
                .collect()
        };
        let passwords: Vec<&str> = pairs.iter().map(|(_, p)| p.as_str()).collect();
        let counts = crate::breach::pwned_counts(&passwords)?;
        Ok(pairs
            .iter()
            .zip(counts)
            .filter(|(_, count)| *count > 0)
            .map(|((id, _), count)| (id.clone(), count))
            .collect())
    }

    // ---- passkeys ------------------------------------------------------

    fn passkey_summary(p: &Passkey) -> PasskeySummary {
        PasskeySummary {
            id: p.id.clone(),
            rp_id: p.rp_id.clone(),
            rp_name: p.rp_name.clone(),
            user_name: p.user_name.clone(),
            display_name: p.display_name.clone(),
            created_ms: p.created_ms,
            last_used_ms: p.last_used_ms,
        }
    }

    pub fn list_passkeys(&self) -> Vec<PasskeySummary> {
        let inner = self.inner.lock();
        let mut out: Vec<PasskeySummary> = inner
            .data
            .passkeys
            .iter()
            .filter(|p| !p.deleted)
            .map(Self::passkey_summary)
            .collect();
        out.sort_by(|a, b| a.rp_id.cmp(&b.rp_id).then_with(|| a.user_name.cmp(&b.user_name)));
        out
    }

    /// Passkeys for a relying party; `allow` (raw credential ids) narrows it.
    pub fn passkeys_for(&self, rp_id: &str, allow: &[Vec<u8>]) -> Vec<PasskeySummary> {
        let allowed: Vec<String> = allow.iter().map(|id| B64URL.encode(id)).collect();
        let inner = self.inner.lock();
        inner
            .data
            .passkeys
            .iter()
            .filter(|p| !p.deleted && p.rp_id == rp_id && (allowed.is_empty() || allowed.contains(&p.id)))
            .map(Self::passkey_summary)
            .collect()
    }

    /// Whether any of `ids` (raw credential ids) already exists for `rp_id`
    /// (the `excludeCredentials` check).
    pub fn has_passkey(&self, rp_id: &str, ids: &[Vec<u8>]) -> bool {
        let wanted: Vec<String> = ids.iter().map(|id| B64URL.encode(id)).collect();
        self.inner
            .lock()
            .data
            .passkeys
            .iter()
            .any(|p| !p.deleted && p.rp_id == rp_id && wanted.contains(&p.id))
    }

    /// Makes and stores a new passkey. A user with a passkey already for the
    /// same site and user handle gets the old one replaced.
    pub fn create_passkey(&self, request: &CreateRequest<'_>) -> Result<Created, PasswordError> {
        let created = passkey::make_credential(request)?;
        let handle = created.record.user_handle.clone();
        let record = created.record.clone();
        self.edit(|data| {
            for old in data
                .passkeys
                .iter_mut()
                .filter(|p| !p.deleted && p.rp_id == record.rp_id && p.user_handle == handle)
            {
                *old = Passkey::tombstone(&old.id.clone(), now_ms());
            }
            data.passkeys.push(record);
        })?;
        Ok(created)
    }

    /// Signs an assertion with the stored passkey `id`.
    pub fn assert_passkey(&self, id: &str, rp_id: &str, client_data_json: &[u8]) -> Result<Asserted, PasswordError> {
        let mut inner = self.inner.lock();
        let record = inner
            .data
            .passkeys
            .iter_mut()
            .find(|p| p.id == id && !p.deleted && p.rp_id == rp_id)
            .ok_or(PasswordError::NotFound)?;
        let asserted = passkey::assert_credential(record, client_data_json)?;
        record.last_used_ms = now_ms();
        self.save(&inner)?;
        Ok(asserted)
    }

    pub fn delete_passkey(&self, id: &str) -> Result<(), PasswordError> {
        match self.edit(|data| remove(&mut data.passkeys, id))? {
            true => Ok(()),
            false => Err(PasswordError::NotFound),
        }
    }

    // ---- addresses -----------------------------------------------------

    pub fn list_addresses(&self) -> Vec<Address> {
        self.inner.lock().data.addresses.iter().filter(|a| !a.deleted).cloned().collect()
    }

    /// Adds (empty `id`) or replaces an address; returns its id.
    pub fn save_address(&self, mut address: Address) -> Result<String, PasswordError> {
        if address.id.is_empty() {
            address.id = new_id();
        }
        address.deleted = false;
        address.modified_ms = now_ms();
        let id = address.id.clone();
        self.edit(|data| upsert(&mut data.addresses, address))?;
        Ok(id)
    }

    pub fn delete_address(&self, id: &str) -> Result<(), PasswordError> {
        match self.edit(|data| remove(&mut data.addresses, id))? {
            true => Ok(()),
            false => Err(PasswordError::NotFound),
        }
    }

    // ---- cards -----------------------------------------------------------

    pub fn card_summary(card: &Card) -> CardSummary {
        let digits: String = card.number.chars().filter(char::is_ascii_digit).collect();
        CardSummary {
            id: card.id.clone(),
            nickname: card.nickname.clone(),
            name_on_card: card.name_on_card.clone(),
            brand: card_brand(&digits).to_owned(),
            last4: digits.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect(),
            exp_month: card.exp_month,
            exp_year: card.exp_year,
            modified_ms: card.modified_ms,
        }
    }

    pub fn list_cards(&self) -> Vec<CardSummary> {
        self.inner
            .lock()
            .data
            .cards
            .iter()
            .filter(|c| !c.deleted)
            .map(Self::card_summary)
            .collect()
    }

    /// The full card, for filling a payment form after the user chose it.
    pub fn card_for_fill(&self, id: &str) -> Result<Card, PasswordError> {
        self.inner
            .lock()
            .data
            .cards
            .iter()
            .find(|c| c.id == id && !c.deleted)
            .cloned()
            .ok_or(PasswordError::NotFound)
    }

    pub fn address_for_fill(&self, id: &str) -> Result<Address, PasswordError> {
        self.inner
            .lock()
            .data
            .addresses
            .iter()
            .find(|a| a.id == id && !a.deleted)
            .cloned()
            .ok_or(PasswordError::NotFound)
    }

    /// Adds (empty `id`) or replaces a card; the number must pass the Luhn check.
    pub fn save_card(&self, mut card: Card) -> Result<String, PasswordError> {
        let digits: String = card.number.chars().filter(char::is_ascii_digit).collect();
        if !(12..=19).contains(&digits.len()) || !luhn(&digits) {
            return Err(PasswordError::Invalid("the card number is not valid".into()));
        }
        if !(1..=12).contains(&card.exp_month) {
            return Err(PasswordError::Invalid("the expiry month is not valid".into()));
        }
        card.number = digits;
        if card.id.is_empty() {
            card.id = new_id();
        }
        card.deleted = false;
        card.modified_ms = now_ms();
        let id = card.id.clone();
        self.edit(|data| upsert(&mut data.cards, card))?;
        Ok(id)
    }

    pub fn delete_card(&self, id: &str) -> Result<(), PasswordError> {
        match self.edit(|data| remove(&mut data.cards, id))? {
            true => Ok(()),
            false => Err(PasswordError::NotFound),
        }
    }

    // ---- sync (W19) ----------------------------------------------------

    /// Records changed after `since_ms` (0 = everything), tombstones included.
    /// The sync engine seals each `json` with its chain keys before upload.
    pub fn export_records(&self, since_ms: u64) -> Vec<SyncRecord> {
        let inner = self.inner.lock();
        let data = &inner.data;
        let mut out = Vec::new();
        out.extend(data.logins.iter().filter(|r| r.modified_ms > since_ms).map(|r| sync_record(COLLECTION_PASSWORDS, r)));
        out.extend(data.passkeys.iter().filter(|r| r.modified_ms > since_ms).map(|r| sync_record(COLLECTION_PASSKEYS, r)));
        out.extend(data.addresses.iter().filter(|r| r.modified_ms > since_ms).map(|r| sync_record(COLLECTION_ADDRESSES, r)));
        out.extend(data.cards.iter().filter(|r| r.modified_ms > since_ms).map(|r| sync_record(COLLECTION_PAYMENTS, r)));
        if data.settings.modified_ms > since_ms {
            out.push(SyncRecord {
                collection: COLLECTION_AUTOFILL.to_owned(),
                key: "settings".to_owned(),
                deleted: false,
                modified_ms: data.settings.modified_ms,
                json: serde_json::to_string(&data.settings).unwrap_or_default(),
            });
        }
        out
    }

    /// Applies records downloaded by the sync engine (already decrypted).
    /// Newer wins per record. Returns how many changed locally.
    pub fn apply_remote(&self, records: &[SyncRecord]) -> Result<usize, PasswordError> {
        let mut inner = self.inner.lock();
        let changed = {
            let data = &mut inner.data;
            let mut changed = 0;
            for r in records {
                let applied = match r.collection.as_str() {
                    COLLECTION_PASSWORDS => merge(&mut data.logins, &r.key, r.deleted, r.modified_ms, &r.json),
                    COLLECTION_PASSKEYS => merge(&mut data.passkeys, &r.key, r.deleted, r.modified_ms, &r.json),
                    COLLECTION_ADDRESSES => merge(&mut data.addresses, &r.key, r.deleted, r.modified_ms, &r.json),
                    COLLECTION_PAYMENTS => merge(&mut data.cards, &r.key, r.deleted, r.modified_ms, &r.json),
                    COLLECTION_AUTOFILL if r.key == "settings" && r.modified_ms > data.settings.modified_ms => {
                        match serde_json::from_str::<AutofillSettings>(&r.json) {
                            Ok(mut settings) => {
                                settings.modified_ms = r.modified_ms;
                                data.settings = settings;
                                true
                            }
                            Err(_) => false,
                        }
                    }
                    _ => false,
                };
                if applied {
                    changed += 1;
                }
            }
            changed
        };
        if changed > 0 {
            self.save(&inner)?;
        }
        Ok(changed)
    }

    /// All logins as CSV (`name,url,username,password,note`), the layout other
    /// browsers import. Only call this after the user confirmed an export:
    /// the text holds every password in the clear.
    pub fn export_csv(&self) -> String {
        let inner = self.inner.lock();
        let rows: Vec<[String; 5]> = inner
            .data
            .logins
            .iter()
            .filter(|l| !l.deleted)
            .map(|l| {
                [
                    origin::host_of(&l.origin).unwrap_or_default(),
                    l.origin.clone(),
                    l.username.clone(),
                    l.password.clone(),
                    l.note.clone(),
                ]
            })
            .collect();
        crate::csv::write(&rows)
    }

    /// Imports a CSV export from another browser. Columns are found by their
    /// header names (`url`/`origin`, `username`/`login`, `password`). Returns
    /// how many logins were added.
    pub fn import_csv(&self, text: &str) -> Result<usize, PasswordError> {
        let rows = crate::csv::parse(text);
        let Some((header, body)) = rows.split_first() else {
            return Ok(0);
        };
        let column = |names: &[&str]| {
            header
                .iter()
                .position(|h| names.contains(&h.trim().to_ascii_lowercase().as_str()))
        };
        let url = column(&["url", "origin", "login_uri", "website"])
            .ok_or_else(|| PasswordError::Invalid("the file has no url column".into()))?;
        let password = column(&["password", "login_password"])
            .ok_or_else(|| PasswordError::Invalid("the file has no password column".into()))?;
        let username = column(&["username", "login", "login_username", "user"]);
        let items: Vec<(String, String, String)> = body
            .iter()
            .filter_map(|row| {
                Some((
                    row.get(url)?.clone(),
                    username.and_then(|i| row.get(i)).cloned().unwrap_or_default(),
                    row.get(password)?.clone(),
                ))
            })
            .collect();
        self.import_logins(&items)
    }
}

/// Card brand from the number's leading digits.
pub fn card_brand(digits: &str) -> &'static str {
    let prefix = |n: usize| digits.get(..n).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    if digits.starts_with('4') {
        "visa"
    } else if (51..=55).contains(&prefix(2)) || (2221..=2720).contains(&prefix(4)) {
        "mastercard"
    } else if matches!(prefix(2), 34 | 37) {
        "amex"
    } else if prefix(4) == 6011 || prefix(2) == 65 || (644..=649).contains(&prefix(3)) {
        "discover"
    } else if matches!(prefix(2), 60 | 81 | 82) || (508..=509).contains(&prefix(3)) {
        "rupay"
    } else if (3528..=3589).contains(&prefix(4)) {
        "jcb"
    } else {
        "card"
    }
}

/// Luhn checksum.
pub fn luhn(digits: &str) -> bool {
    let mut sum = 0;
    for (index, ch) in digits.chars().rev().enumerate() {
        let Some(mut d) = ch.to_digit(10) else { return false };
        if index % 2 == 1 {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
    }
    sum % 10 == 0 && !digits.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> (PasswordStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("aries-pw-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // Tests use a file key so they never touch the desktop keyring.
        let key: VaultKey = zeroize::Zeroizing::new([3u8; 32]);
        let store = PasswordStore {
            dir: dir.clone(),
            inner: Mutex::new(Inner { key, source: KeySource::File, data: VaultData { version: 1, ..Default::default() } }),
        };
        (store, dir)
    }

    #[test]
    fn save_decide_and_sync() {
        let (store, dir) = temp_store("a");
        assert_eq!(store.decide_save("https://x.test/login", "ann", "pw1"), SaveDecision::New);
        let outcome = store.save_login("https://x.test/login", "ann", "pw1", "").unwrap();
        let SaveOutcome::Added(id) = outcome else { panic!("expected add") };
        assert_eq!(store.decide_save("https://x.test/", "ann", "pw1"), SaveDecision::Skip);
        assert_eq!(store.decide_save("https://x.test/", "ann", "pw2"), SaveDecision::Update(id.clone()));
        assert!(!fs::read(dir.join(VAULT_FILE)).unwrap().windows(3).any(|w| w == b"pw1"));
        let exported = store.export_records(0);
        assert_eq!(exported.len(), 1);
        store.delete_login(&id).unwrap();
        assert!(store.list_logins("").is_empty());
        // Older remote copy must not bring the login back.
        assert_eq!(store.apply_remote(&exported).unwrap(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn card_checks() {
        assert!(luhn("4242424242424242"));
        assert!(!luhn("4242424242424241"));
        assert_eq!(card_brand("4242424242424242"), "visa");
        assert_eq!(card_brand("5555555555554444"), "mastercard");
        assert_eq!(card_brand("378282246310005"), "amex");
    }
}
