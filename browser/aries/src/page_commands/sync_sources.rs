//! Bookmarks, history and settings as `aries-sync` sources (the password
//! vault registers its own three in `aries-passwords`).
//!
//! The sync engine finds changes by comparing snapshots, so these sources
//! only list records and apply what other devices sent:
//!
//! * `bookmarks`: one record per link, id = folder path + address. Folders
//!   are created on demand under the root; an empty folder is not synced.
//! * `history`: one record per address with its title and last visit (Unix
//!   seconds). History is off by default in the Sync page (`DATA_TYPES`).
//! * `settings`: one record with the settings that make sense on every
//!   device (theme, palette, search engine, home page, start-up page, ad
//!   blocking). Window sizes, the wallpaper file, the AI panel, the process
//!   model and the MCP server stay on the device.

use std::sync::Arc;

use aries_sync::{LocalRecord, RemoteChange, SyncSource, register_source};
use serde_json::{Value, json};

/// Most history addresses one snapshot lists (the newest).
const MAX_HISTORY: usize = 5_000;
/// The keys of `settings.json` that sync.
const SYNCED_SETTINGS: &[&str] = &["theme", "palette", "search_engine", "home_url", "startup", "block_ads"];

/// Registers the three sources. Call once at startup, after the stores open.
pub fn register() {
    register_source(Arc::new(Bookmarks));
    register_source(Arc::new(History));
    register_source(Arc::new(SettingsSource));
}

fn stores() -> Result<&'static aries_stores::Stores, String> {
    super::storage::stores().ok_or_else(|| "the profile stores are not open".to_owned())
}

// ---- bookmarks ---------------------------------------------------------------------

struct Bookmarks;

const PATH_SEPARATOR: char = '\u{1f}';

fn walk(nodes: &[aries_stores::BookmarkNode], path: &mut Vec<String>, out: &mut Vec<LocalRecord>) {
    for node in nodes {
        let bookmark = &node.bookmark;
        if bookmark.is_folder {
            path.push(bookmark.title.clone());
            walk(&node.children, path, out);
            path.pop();
        } else if let Some(url) = bookmark.url.as_ref() {
            let folder = path.join(&PATH_SEPARATOR.to_string());
            out.push(LocalRecord {
                id: format!("{folder}{PATH_SEPARATOR}{url}"),
                modified_ms: u64::try_from(bookmark.added_at).unwrap_or(0).saturating_mul(1000),
                value: json!({ "title": bookmark.title, "url": url, "folder": path.clone() }),
            });
        }
    }
}

/// The folder with this path under the root, created when missing.
fn ensure_folder(store: &aries_stores::BookmarkStore, path: &[String]) -> Result<i64, String> {
    let mut parent = aries_stores::ROOT_ID;
    for title in path {
        let children = store.children(parent).map_err(|e| e.to_string())?;
        parent = match children.iter().find(|child| child.is_folder && child.title == *title) {
            Some(folder) => folder.id,
            None => store.add_folder(parent, title).map_err(|e| e.to_string())?,
        };
    }
    Ok(parent)
}

/// The folder with this path, without creating it.
fn find_folder(store: &aries_stores::BookmarkStore, path: &[String]) -> Option<i64> {
    let mut parent = aries_stores::ROOT_ID;
    for title in path {
        let children = store.children(parent).ok()?;
        parent = children.iter().find(|child| child.is_folder && child.title == *title)?.id;
    }
    Some(parent)
}

fn split_bookmark_id(id: &str) -> Option<(Vec<String>, String)> {
    let (folder, url) = id.rsplit_once(PATH_SEPARATOR)?;
    let path = if folder.is_empty() {
        Vec::new()
    } else {
        folder.split(PATH_SEPARATOR).map(str::to_owned).collect()
    };
    Some((path, url.to_owned()))
}

impl SyncSource for Bookmarks {
    fn collection(&self) -> &'static str {
        "bookmarks"
    }

    fn snapshot(&self) -> Result<Vec<LocalRecord>, String> {
        let tree = stores()?.bookmarks.tree(aries_stores::ROOT_ID).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        walk(&tree, &mut Vec::new(), &mut out);
        Ok(out)
    }

    fn apply(&self, changes: &[RemoteChange]) -> Result<(), String> {
        let store = &stores()?.bookmarks;
        for change in changes {
            match change {
                RemoteChange::Upsert(record) => {
                    let Some(url) = record.value.get("url").and_then(Value::as_str) else { continue };
                    let title = record.value.get("title").and_then(Value::as_str).unwrap_or(url);
                    let path: Vec<String> = record
                        .value
                        .get("folder")
                        .and_then(Value::as_array)
                        .map(|list| list.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default();
                    let folder = ensure_folder(store, &path)?;
                    let children = store.children(folder).map_err(|e| e.to_string())?;
                    match children.iter().find(|child| child.url.as_deref() == Some(url)) {
                        Some(existing) if existing.title != title => {
                            store.rename(existing.id, title).map_err(|e| e.to_string())?;
                        }
                        Some(_) => {}
                        None => {
                            store.add_link(folder, title, url).map_err(|e| e.to_string())?;
                        }
                    }
                }
                RemoteChange::Delete { id } => {
                    let Some((path, url)) = split_bookmark_id(id) else { continue };
                    let Some(folder) = find_folder(store, &path) else { continue };
                    let children = store.children(folder).map_err(|e| e.to_string())?;
                    for child in children.iter().filter(|child| child.url.as_deref() == Some(url.as_str())) {
                        store.remove(child.id).map_err(|e| e.to_string())?;
                    }
                }
            }
        }
        Ok(())
    }
}

// ---- history -----------------------------------------------------------------------

struct History;

impl SyncSource for History {
    fn collection(&self) -> &'static str {
        "history"
    }

    fn snapshot(&self) -> Result<Vec<LocalRecord>, String> {
        let entries = stores()?.history.recent(MAX_HISTORY, None).map_err(|e| e.to_string())?;
        Ok(entries
            .into_iter()
            .map(|entry| LocalRecord {
                modified_ms: u64::try_from(entry.last_visit).unwrap_or(0).saturating_mul(1000),
                value: json!({ "url": entry.url, "title": entry.title, "last_visit": entry.last_visit }),
                id: entry.url,
            })
            .collect())
    }

    fn apply(&self, changes: &[RemoteChange]) -> Result<(), String> {
        let store = &stores()?.history;
        let mut visits = Vec::new();
        for change in changes {
            match change {
                RemoteChange::Upsert(record) => {
                    let Some(url) = record.value.get("url").and_then(Value::as_str) else { continue };
                    visits.push(aries_stores::import::ImportedVisit {
                        url: url.to_owned(),
                        title: record.value.get("title").and_then(Value::as_str).unwrap_or_default().to_owned(),
                        visited_at: record.value.get("last_visit").and_then(Value::as_i64).unwrap_or(0),
                    });
                }
                RemoteChange::Delete { id } => {
                    store.delete_url(id).map_err(|e| e.to_string())?;
                }
            }
        }
        if !visits.is_empty() {
            // Importing the same visit twice adds nothing.
            store.import_visits(&visits).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

// ---- settings ----------------------------------------------------------------------

struct SettingsSource;

impl SyncSource for SettingsSource {
    fn collection(&self) -> &'static str {
        "settings"
    }

    fn snapshot(&self) -> Result<Vec<LocalRecord>, String> {
        let all = serde_json::to_value(crate::settings::get()).map_err(|e| e.to_string())?;
        let mut value = serde_json::Map::new();
        for key in SYNCED_SETTINGS {
            if let Some(entry) = all.get(*key) {
                value.insert((*key).to_owned(), entry.clone());
            }
        }
        let modified_ms = std::fs::metadata(crate::settings::config_dir().join("settings.json"))
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_millis() as u64);
        Ok(vec![LocalRecord { id: "settings".to_owned(), modified_ms, value: Value::Object(value) }])
    }

    fn apply(&self, changes: &[RemoteChange]) -> Result<(), String> {
        for change in changes {
            let RemoteChange::Upsert(record) = change else { continue };
            if record.id != "settings" {
                continue;
            }
            let mut merged = serde_json::to_value(crate::settings::get()).map_err(|e| e.to_string())?;
            for key in SYNCED_SETTINGS {
                if let (Some(value), Some(object)) = (record.value.get(*key), merged.as_object_mut()) {
                    object.insert((*key).to_owned(), value.clone());
                }
            }
            // A value this version cannot read keeps the local settings.
            let Ok(next) = serde_json::from_value::<crate::settings::Settings>(merged) else { continue };
            crate::content_blocking::set_enabled(next.block_ads);
            crate::settings::update(move |settings| *settings = next);
        }
        Ok(())
    }
}
