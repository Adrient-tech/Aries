//! Plugs the vault into `aries-sync`. Built with the `sync` feature.
//!
//! The sync server accepts a fixed list of collections, and that list has
//! `passwords`, `passkeys` and `autofill` but no separate address or payment
//! collection. So `autofill` carries three kinds of record, told apart by the
//! record id: `settings`, `address:<id>` and `card:<id>`. (The vault's own
//! [`crate::records::SyncRecord`] still names five collections; this module
//! maps the last two onto `autofill`.)
//!
//! Deleted records are absent from a snapshot; the sync engine finds
//! deletions by comparing snapshots. Values are plain JSON here: the sync
//! engine seals every record with the chain keys before upload.

use std::sync::Arc;

use aries_sync::{LocalRecord, RemoteChange, SyncSource, register_source};

use crate::records::*;
use crate::store::{PasswordStore, set_change_hook};

struct Source {
    store: &'static PasswordStore,
    collection: &'static str,
}

/// Splits an `autofill` record id into the vault collection and its key.
fn autofill_key(id: &str) -> Option<(&'static str, String)> {
    if id == "settings" {
        Some((COLLECTION_AUTOFILL, "settings".to_owned()))
    } else if let Some(rest) = id.strip_prefix("address:") {
        Some((COLLECTION_ADDRESSES, rest.to_owned()))
    } else {
        id.strip_prefix("card:").map(|rest| (COLLECTION_PAYMENTS, rest.to_owned()))
    }
}

fn sync_id(record: &SyncRecord) -> String {
    match record.collection.as_str() {
        COLLECTION_ADDRESSES => format!("address:{}", record.key),
        COLLECTION_PAYMENTS => format!("card:{}", record.key),
        _ => record.key.clone(),
    }
}

impl SyncSource for Source {
    fn collection(&self) -> &'static str {
        self.collection
    }

    fn snapshot(&self) -> Result<Vec<LocalRecord>, String> {
        Ok(self
            .store
            .export_records(0)
            .into_iter()
            .filter(|r| !r.deleted)
            .filter(|r| match self.collection {
                COLLECTION_AUTOFILL => matches!(
                    r.collection.as_str(),
                    COLLECTION_AUTOFILL | COLLECTION_ADDRESSES | COLLECTION_PAYMENTS
                ),
                other => r.collection == other,
            })
            .filter_map(|r| {
                let value = serde_json::from_str(&r.json).ok()?;
                Some(LocalRecord { id: sync_id(&r), modified_ms: r.modified_ms, value })
            })
            .collect())
    }

    fn apply(&self, changes: &[RemoteChange]) -> Result<(), String> {
        let now = now_ms();
        let mut records = Vec::with_capacity(changes.len());
        for change in changes {
            let (id, deleted, modified_ms, json) = match change {
                RemoteChange::Upsert(record) => {
                    (record.id.as_str(), false, record.modified_ms, record.value.to_string())
                }
                RemoteChange::Delete { id } => (id.as_str(), true, now, "{}".to_owned()),
            };
            let (collection, key) = if self.collection == COLLECTION_AUTOFILL {
                match autofill_key(id) {
                    Some(found) => found,
                    None => continue,
                }
            } else {
                (self.collection, id.to_owned())
            };
            records.push(SyncRecord { collection: collection.to_owned(), key, deleted, modified_ms, json });
        }
        self.store.apply_remote(&records).map(|_| ()).map_err(|e| e.to_string())
    }
}

/// Registers the three sync collections the vault serves and makes local
/// edits wake the sync engine.
pub fn register(store: &'static PasswordStore) {
    for collection in [COLLECTION_PASSWORDS, COLLECTION_PASSKEYS, COLLECTION_AUTOFILL] {
        register_source(Arc::new(Source { store, collection }));
    }
    set_change_hook(aries_sync::notify_changed);
}
