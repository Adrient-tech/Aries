//! Site permission store for the platform APIs (notifications, geolocation,
//! clipboard-read, microphone, ...).
//!
//! Decisions are saved in `~/.config/aries/desktop-permissions.json` as
//! `{ origin: { permission: "granted" | "denied" } }`. A missing entry is
//! "prompt". The browser window installs a prompter with [`set_prompter`]; the
//! prompter runs on the bridge worker thread and may block until the user
//! answers. Without a prompter, [`request`] cannot ask, so it leaves the state
//! at "prompt" and the API reports the request as not allowed.

use crate::paths::config_dir;
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Granted,
    Denied,
    Prompt,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Granted => "granted",
            State::Denied => "denied",
            State::Prompt => "prompt",
        }
    }
}

/// `(origin, permission)` -> `Some(true)` allow, `Some(false)` block, `None` dismissed.
pub type Prompter = dyn Fn(&str, &str) -> Option<bool> + Send + Sync;

static PROMPTER: Mutex<Option<Arc<Prompter>>> = Mutex::new(None);
static STORE: Mutex<Option<Map<String, Value>>> = Mutex::new(None);

pub fn set_prompter(prompter: impl Fn(&str, &str) -> Option<bool> + Send + Sync + 'static) {
    *PROMPTER.lock() = Some(Arc::new(prompter));
}

fn file() -> std::path::PathBuf {
    config_dir().join("desktop-permissions.json")
}

fn with_store<R>(f: impl FnOnce(&mut Map<String, Value>) -> R) -> R {
    let mut guard = STORE.lock();
    let map = guard.get_or_insert_with(|| {
        std::fs::read(file())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| match value {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default()
    });
    f(map)
}

fn save(map: &Map<String, Value>) {
    let _ = std::fs::create_dir_all(config_dir());
    if let Ok(bytes) = serde_json::to_vec_pretty(map) {
        let _ = std::fs::write(file(), bytes);
    }
}

/// What a permission is before anyone decided. Wake lock and clipboard-write
/// need no prompt in other browsers either.
pub fn default_state(name: &str) -> State {
    match name {
        "screen-wake-lock" | "clipboard-write" | "sanitizer" => State::Granted,
        _ => State::Prompt,
    }
}

pub fn query(origin: &str, name: &str) -> State {
    if origin.is_empty() || origin == "null" {
        return State::Denied;
    }
    let stored = with_store(|map| {
        map.get(origin).and_then(|entry| entry.get(name)).and_then(Value::as_str).map(str::to_owned)
    });
    match stored.as_deref() {
        Some("granted") => State::Granted,
        Some("denied") => State::Denied,
        _ => default_state(name),
    }
}

pub fn set(origin: &str, name: &str, state: State) {
    with_store(|map| {
        let entry = map.entry(origin.to_owned()).or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(entry) = entry {
            match state {
                State::Prompt => {
                    entry.remove(name);
                }
                _ => {
                    entry.insert(name.to_owned(), Value::String(state.as_str().to_owned()));
                }
            }
        }
        save(map);
    });
}

/// Ask the user when the state is "prompt". Never prompts for an already decided permission.
pub fn request(origin: &str, name: &str) -> State {
    let current = query(origin, name);
    if current != State::Prompt {
        return current;
    }
    let prompter = PROMPTER.lock().clone();
    let Some(prompter) = prompter else {
        return State::Prompt;
    };
    match prompter(origin, name) {
        Some(true) => {
            set(origin, name, State::Granted);
            State::Granted
        }
        Some(false) => {
            set(origin, name, State::Denied);
            State::Denied
        }
        None => State::Prompt,
    }
}
