//! What a data store implements to be synced.
//!
//! A store (bookmarks in `aries-stores`, passwords in `aries-passwords`, ...)
//! implements [`SyncSource`] once and registers it with [`register_source`].
//! The engine does the rest: it finds changes by comparing a snapshot with
//! what it uploaded last time, so a store does not have to track changes.
//! After a local edit the store may call [`crate::notify_changed`] so the
//! change goes out within seconds instead of at the next 5 minute round.

use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::Value;

/// The data types a user can switch on or off. The id is also the server
/// collection name (the server accepts exactly these names).
pub const DATA_TYPES: &[DataType] = &[
    DataType { id: "bookmarks", label: "Bookmarks", default_on: true },
    DataType { id: "history", label: "History", default_on: false },
    DataType { id: "tabs", label: "Open tabs", default_on: true },
    DataType { id: "settings", label: "Settings", default_on: true },
    DataType { id: "passwords", label: "Passwords", default_on: true },
    DataType { id: "passkeys", label: "Passkeys", default_on: true },
    DataType { id: "autofill", label: "Autofill", default_on: true },
    DataType { id: "extensions", label: "Extensions", default_on: true },
    DataType { id: "notes", label: "Notes", default_on: true },
    DataType { id: "tasks", label: "Tasks", default_on: true },
    DataType { id: "reading_list", label: "Reading list", default_on: true },
    DataType { id: "search_engines", label: "Search engines", default_on: true },
];

#[derive(Clone, Copy, Debug)]
pub struct DataType {
    pub id: &'static str,
    pub label: &'static str,
    pub default_on: bool,
}

/// One record as a store sees it.
#[derive(Clone, Debug)]
pub struct LocalRecord {
    /// Natural id, stable across devices (a URL, a GUID, a site + user name).
    /// The server never sees it; it is hashed into an opaque key.
    pub id: String,
    /// When the user last changed it, in milliseconds since the Unix epoch.
    /// The newer side wins a conflict.
    pub modified_ms: u64,
    /// The record content. Must not contain anything the store wants to keep
    /// device-local (window ids, file paths).
    pub value: Value,
}

/// A change that arrived from another device.
#[derive(Clone, Debug)]
pub enum RemoteChange {
    /// Add the record or replace the one with the same id.
    Upsert(LocalRecord),
    /// Remove the record with this id.
    Delete { id: String },
}

pub trait SyncSource: Send + Sync {
    /// One of the ids in [`DATA_TYPES`].
    fn collection(&self) -> &'static str;

    /// Every record currently in the store (deleted ones are simply absent).
    fn snapshot(&self) -> Result<Vec<LocalRecord>, String>;

    /// Applies changes from other devices. It must not make the store report
    /// them as local edits again (the engine would find them equal to what it
    /// just stored, so an echo is harmless but wasteful).
    fn apply(&self, changes: &[RemoteChange]) -> Result<(), String>;
}

static SOURCES: Mutex<Vec<Arc<dyn SyncSource>>> = Mutex::new(Vec::new());

/// Registers a store. A second source for the same collection replaces the first.
pub fn register_source(source: Arc<dyn SyncSource>) {
    let mut all = SOURCES.lock();
    all.retain(|s| s.collection() != source.collection());
    all.push(source);
}

pub(crate) fn source_for(collection: &str) -> Option<Arc<dyn SyncSource>> {
    SOURCES.lock().iter().find(|s| s.collection() == collection).cloned()
}

/// Collections that have a registered store.
pub fn available_collections() -> Vec<&'static str> {
    SOURCES.lock().iter().map(|s| s.collection()).collect()
}
