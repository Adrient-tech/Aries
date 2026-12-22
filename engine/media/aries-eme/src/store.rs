//! Storage for `persistent-license` sessions, one JSON file per origin.
//!
//! The browser sets the folder once with [`set_license_store_root`] (the
//! profile's `MediaLicenses` folder). Without a folder (private profiles, or a
//! host that never set one) records live in memory and end with the process,
//! which is what a private window expects. File names are a hash of the
//! origin, so the folder does not reveal which sites stored licenses.
//! Limits: 64 sessions per origin, 256 keys per session.

use parking_lot::Mutex;
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::LazyLock,
};

pub const MAX_SESSIONS_PER_ORIGIN: usize = 64;

/// key id -> key, for one stored session.
pub(crate) type StoredKeys = BTreeMap<Vec<u8>, [u8; 16]>;

static ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);
static MEMORY: LazyLock<Mutex<HashMap<String, BTreeMap<String, StoredKeys>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Where persistent licenses are written. `None` keeps them in memory only.
pub fn set_license_store_root(root: Option<PathBuf>) {
    *ROOT.lock() = root;
}

fn file_for(origin: &str) -> Option<PathBuf> {
    let root = ROOT.lock().clone()?;
    let digest = openssl::sha::sha256(origin.as_bytes());
    let name: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Some(root.join(format!("{name}.json")))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok()).collect()
}

fn read_all(origin: &str) -> BTreeMap<String, StoredKeys> {
    let Some(path) = file_for(origin) else {
        return MEMORY.lock().get(origin).cloned().unwrap_or_default();
    };
    let Ok(text) = std::fs::read_to_string(path) else { return BTreeMap::new() };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { return BTreeMap::new() };
    let mut out = BTreeMap::new();
    if value.get("origin").and_then(|o| o.as_str()) != Some(origin) {
        return out;
    }
    for (session, keys) in value.get("sessions").and_then(|s| s.as_object()).into_iter().flatten() {
        let mut stored = StoredKeys::new();
        for (kid, key) in keys.as_object().into_iter().flatten() {
            if let (Some(kid), Some(key)) = (unhex(kid), key.as_str().and_then(unhex))
                && let Ok(key) = <[u8; 16]>::try_from(key)
            {
                stored.insert(kid, key);
            }
        }
        out.insert(session.clone(), stored);
    }
    out
}

fn write_all(origin: &str, sessions: &BTreeMap<String, StoredKeys>) -> Result<(), String> {
    let Some(path) = file_for(origin) else {
        MEMORY.lock().insert(origin.to_owned(), sessions.clone());
        return Ok(());
    };
    if sessions.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let json = serde_json::json!({
        "origin": origin,
        "sessions": sessions.iter().map(|(id, keys)| {
            (id.clone(), serde_json::Value::Object(keys.iter().map(|(kid, key)| (hex(kid), serde_json::Value::String(hex(key)))).collect()))
        }).collect::<serde_json::Map<_, _>>(),
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    // Write then rename, so a crash never leaves half a file.
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, json.to_string()).map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, &path).map_err(|error| error.to_string())
}

pub(crate) fn load(origin: &str, session: &str) -> Option<StoredKeys> {
    read_all(origin).remove(session)
}

pub(crate) fn save(origin: &str, session: &str, keys: &StoredKeys) -> Result<(), String> {
    let mut all = read_all(origin);
    if !all.contains_key(session) && all.len() >= MAX_SESSIONS_PER_ORIGIN {
        return Err("too many stored license sessions for this site".to_owned());
    }
    all.insert(session.to_owned(), keys.clone());
    write_all(origin, &all)
}

pub(crate) fn delete(origin: &str, session: &str) -> Result<(), String> {
    let mut all = read_all(origin);
    if all.remove(session).is_some() {
        write_all(origin, &all)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_in_memory() {
        let origin = "https://store-test.example";
        let mut keys = StoredKeys::new();
        keys.insert(vec![1, 2, 3], [9; 16]);
        save(origin, "a", &keys).unwrap();
        assert_eq!(load(origin, "a"), Some(keys));
        delete(origin, "a").unwrap();
        assert_eq!(load(origin, "a"), None);
        assert_eq!(unhex(&hex(&[0, 255, 16])), Some(vec![0, 255, 16]));
    }
}
