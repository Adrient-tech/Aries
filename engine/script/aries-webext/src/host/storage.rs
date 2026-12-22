//! `chrome.storage.{local,sync,session,managed}` for the extension host.
//! `local` and `sync` persist under the extension's data directory; `sync`
//! is local-only (Aries does not sync extension data yet); `session` lives in
//! memory; `managed` is always empty.

use serde_json::{Map, Value, json};

use super::api::Call;
use super::ExtHost;

const QUOTA_BYTES: usize = 10 * 1024 * 1024;

impl ExtHost {
    /// Handles `storage.<area>.<op>`; `rest` is `<area>.<op>`.
    pub(super) fn storage(&self, call: &Call, rest: &str) -> Result<Value, String> {
        let (area, op) = rest.split_once('.').ok_or("bad storage call")?;
        if !matches!(area, "local" | "sync" | "session" | "managed") {
            return Err(format!("storage.{area} does not exist"));
        }
        let arg = call.args.first().cloned().unwrap_or(Value::Null);
        let mut state = self.state.lock();
        let session_key = format!("{}:{area}", call.ext);
        let file = format!("storage-{area}.json");
        let mut values: Map<String, Value> = match area {
            "session" => state.session.get(&session_key).cloned().unwrap_or_default(),
            "managed" => Map::new(),
            _ => self
                .read_json(&call.ext, &file)
                .as_object()
                .cloned()
                .unwrap_or_default(),
        };
        let mut changes = Map::new();
        let result = match op {
            "get" => Value::Object(select(&values, &arg)?),
            "set" => {
                if area == "managed" {
                    return Err("storage.managed is read-only".to_owned());
                }
                let items = arg.as_object().ok_or("storage.set needs an object")?;
                for (key, value) in items {
                    let old = values.insert(key.clone(), value.clone());
                    let mut change = Map::new();
                    if let Some(old) = old {
                        change.insert("oldValue".to_owned(), old);
                    }
                    change.insert("newValue".to_owned(), value.clone());
                    changes.insert(key.clone(), Value::Object(change));
                }
                Value::Null
            }
            "remove" => {
                let keys: Vec<String> = match &arg {
                    Value::String(key) => vec![key.clone()],
                    Value::Array(list) => list
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                    _ => Vec::new(),
                };
                for key in keys {
                    if let Some(old) = values.remove(&key) {
                        changes.insert(key, json!({"oldValue": old}));
                    }
                }
                Value::Null
            }
            "clear" => {
                for (key, old) in std::mem::take(&mut values) {
                    changes.insert(key, json!({"oldValue": old}));
                }
                Value::Null
            }
            "getBytesInUse" => json!(Value::Object(select(&values, &arg)?).to_string().len()),
            _ => return Err(format!("storage.{area}.{op} is not supported in Aries yet")),
        };
        if changes.is_empty() {
            return Ok(result);
        }
        let stored = Value::Object(values);
        if area == "session" {
            if let Value::Object(map) = stored {
                state.session.insert(session_key, map);
            }
        } else {
            if stored.to_string().len() > QUOTA_BYTES {
                return Err("QUOTA_BYTES quota exceeded".to_owned());
            }
            self.write_json(&call.ext, &file, &stored)?;
        }
        let event = json!({"t": "storage", "area": area, "changes": changes});
        for ctx in state.ctxs.values_mut() {
            if ctx.ext == call.ext {
                ctx.queue.push_back(event.clone());
            }
        }
        drop(state);
        self.cv.notify_all();
        Ok(result)
    }
}

/// The entries of `values` that `keys` selects: nothing (all), a key, a list
/// of keys, or an object of defaults.
fn select(values: &Map<String, Value>, keys: &Value) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    match keys {
        Value::Null => out = values.clone(),
        Value::String(key) => {
            if let Some(value) = values.get(key) {
                out.insert(key.clone(), value.clone());
            }
        }
        Value::Array(list) => {
            for key in list.iter().filter_map(Value::as_str) {
                if let Some(value) = values.get(key) {
                    out.insert(key.to_owned(), value.clone());
                }
            }
        }
        Value::Object(defaults) => {
            for (key, default) in defaults {
                let value = values.get(key).cloned().unwrap_or_else(|| default.clone());
                out.insert(key.clone(), value);
            }
        }
        _ => return Err("invalid storage keys".to_owned()),
    }
    Ok(out)
}
