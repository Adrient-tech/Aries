//! W13 page commands: keymap_*, launcher_*, profiles_*, profile_*,
//! default_browser_*, diagnostics_*, focus_control, plus the `aries_*`
//! commands that the plain internal pages (version, gpu, flags, crashes,
//! net-internals, about) call.
//!
//! This file also holds the shortcut table the window reads (see
//! `browser.rs`, section "Shortcuts"), the queue that lets a page-server
//! thread ask the window to run a command, and the profile and private-window
//! launcher. Nothing here touches GPUI.
//!
//! Command ids follow the upstream UI's keymap ids (`tab.new`, `find.show`, ...) so
//! its Keyboard settings page, written against `core`'s command
//! registry, shows Aries' shortcuts without changes. Accelerators use the upstream UI's
//! text form: `Ctrl+Shift+T`, `Alt+Left`, `F11` (`CmdOrCtrl` is accepted).

use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use super::Answer;

// ---------------------------------------------------------------------------
// Shortcut table
// ---------------------------------------------------------------------------

/// One browser command that can have a keyboard shortcut.
pub struct ShellCommand {
    pub id: &'static str,
    pub title: &'static str,
    /// the upstream UI `KeymapGroup`: app, file, edit, view, history, bookmarks, window, help.
    pub group: &'static str,
    /// Default accelerator, empty for none.
    pub keys: &'static str,
}

const fn c(
    id: &'static str,
    title: &'static str,
    group: &'static str,
    keys: &'static str,
) -> ShellCommand {
    ShellCommand { id, title, group, keys }
}

/// Every command with a shortcut, in the order Keyboard settings lists them.
/// Chrome and Firefox keys come first, then the upstream ones.
pub const COMMANDS: &[ShellCommand] = &[
    // File and windows
    c("tab.new", "New Tab", "file", "Ctrl+T"),
    c("window.new", "New Window", "window", "Ctrl+N"),
    c("window.private", "New Private Window", "window", "Ctrl+Shift+N"),
    c("tab.close", "Close Tab", "file", "Ctrl+W"),
    c("window.close", "Close Window", "window", "Ctrl+Shift+W"),
    c("tab.reopen", "Reopen Closed Tab", "history", "Ctrl+Shift+T"),
    c("page.save", "Save Page As…", "file", "Ctrl+S"),
    c("page.print", "Print…", "file", "Ctrl+P"),
    c("page.pdf", "Save Page as PDF", "file", ""),
    c("page.source", "View Page Source", "view", "Ctrl+U"),
    c("page.reader", "Reader Mode", "view", ""),
    c("page.devtools", "Developer Tools", "view", "F12"),
    c("page.devtools.alt", "Developer Tools (alternate)", "view", "Ctrl+Shift+I"),
    c("app.quit", "Quit Aries", "app", "Ctrl+Q"),
    // Edit and find
    c("find.show", "Find in Page", "edit", "Ctrl+F"),
    c("find.next", "Find Next", "edit", "Ctrl+G"),
    c("find.next.alt", "Find Next (alternate)", "edit", "F3"),
    c("find.previous", "Find Previous", "edit", "Ctrl+Shift+G"),
    c("find.previous.alt", "Find Previous (alternate)", "edit", "Shift+F3"),
    // View and navigation
    c("nav.reload", "Reload", "view", "Ctrl+R"),
    c("nav.reload.alt", "Reload (alternate)", "view", "F5"),
    c("nav.reload.hard", "Hard Reload", "view", "Ctrl+Shift+R"),
    c("nav.reload.hard.alt", "Hard Reload (alternate)", "view", "Ctrl+F5"),
    c("nav.stop", "Stop Loading", "view", "Escape"),
    c("window.fullscreen", "Toggle Full Screen", "view", "F11"),
    c("zoom.in", "Zoom In", "view", "Ctrl+="),
    c("zoom.out", "Zoom Out", "view", "Ctrl+-"),
    c("zoom.reset", "Actual Size", "view", "Ctrl+0"),
    c("nav.back", "Back", "history", "Alt+Left"),
    c("nav.forward", "Forward", "history", "Alt+Right"),
    c("nav.home", "Home", "history", "Alt+Home"),
    // Address bar
    c("url.focus", "Focus Address Bar", "view", "Ctrl+L"),
    c("url.focus.alt", "Focus Address Bar (alternate)", "view", "Alt+D"),
    c("url.focus.f6", "Focus Address Bar (F6)", "view", "F6"),
    c("url.search", "Search from the Address Bar", "view", "Ctrl+K"),
    c("url.complete", "Complete Address with www. and .com", "view", "Ctrl+Enter"),
    // Tabs
    c("tab.next", "Next Tab", "window", "Ctrl+PageDown"),
    c("tab.previous", "Previous Tab", "window", "Ctrl+PageUp"),
    c("tab.next.alt", "Next Tab (alternate)", "window", "Ctrl+Tab"),
    c("tab.previous.alt", "Previous Tab (alternate)", "window", "Ctrl+Shift+Tab"),
    c("tab.select.1", "Go to Tab 1", "window", "Ctrl+1"),
    c("tab.select.2", "Go to Tab 2", "window", "Ctrl+2"),
    c("tab.select.3", "Go to Tab 3", "window", "Ctrl+3"),
    c("tab.select.4", "Go to Tab 4", "window", "Ctrl+4"),
    c("tab.select.5", "Go to Tab 5", "window", "Ctrl+5"),
    c("tab.select.6", "Go to Tab 6", "window", "Ctrl+6"),
    c("tab.select.7", "Go to Tab 7", "window", "Ctrl+7"),
    c("tab.select.8", "Go to Tab 8", "window", "Ctrl+8"),
    c("tab.select.last", "Go to Last Tab", "window", "Ctrl+9"),
    c("tab.mute", "Mute or Unmute Tab", "window", "Ctrl+M"),
    c("tab.search", "Search Tabs", "window", "Ctrl+Shift+A"),
    c("tab.split", "Split View: Open or Close", "window", ""),
    c("tab.split.swap", "Split View: Swap Sides", "window", ""),
    c("tab.split.close", "Split View: Close", "window", ""),
    // Bookmarks, history, downloads
    c("bookmark.add", "Bookmark This Page", "bookmarks", "Ctrl+D"),
    c("bookmark.bar", "Show Bookmarks", "bookmarks", "Ctrl+Shift+B"),
    c("tool.bookmarks", "Bookmark Manager", "bookmarks", "Ctrl+Shift+O"),
    c("browser.history", "History", "history", "Ctrl+H"),
    c("browser.downloads", "Downloads", "window", "Ctrl+J"),
    c("browser.clear_data", "Clear Browsing Data…", "history", "Ctrl+Shift+Delete"),
    c("browser.settings", "Settings", "app", "Ctrl+,"),
    // The upstream UI's own
    c("command.palette", "Command Palette", "app", "Ctrl+Shift+P"),
    c("tool.ai", "Ask Aries", "window", "Ctrl+Shift+E"),
    c("tool.notes", "Notes", "window", ""),
    c("tool.tasks", "Tasks", "window", ""),
    c("browser.extensions", "Extensions", "window", ""),
    c("browser.passwords", "Passwords", "window", ""),
    c("browser.library", "Library", "window", ""),
    c("browser.time", "Time", "window", ""),
    c("session.restore", "Restore Previous Session", "history", ""),
    c("tool.media", "Media Controls", "window", ""),
    c("browser.version", "About Aries", "help", ""),
];

/// Reserved: editing and clipboard keys the page and text fields own.
const RESERVED: &[&str] = &[
    "ctrl+c", "ctrl+v", "ctrl+x", "ctrl+a", "ctrl+z", "ctrl+y", "ctrl+shift+z", "ctrl+shift+v",
];

/// Bumped on every keymap change; the window rebuilds its lookup when it moves.
/// A shared JSON null to borrow where a missing argument is needed.
static NULL: Value = Value::Null;

static KEYMAP_VERSION: AtomicU64 = AtomicU64::new(1);
/// True while a settings page records a new shortcut; the window then lets
/// every key through so the page can read it.
static RECORDING: AtomicBool = AtomicBool::new(false);

pub fn keymap_version() -> u64 {
    KEYMAP_VERSION.load(Ordering::Relaxed)
}

pub fn is_recording() -> bool {
    RECORDING.load(Ordering::Relaxed)
}

fn keymap_path() -> PathBuf {
    crate::settings::config_dir().join("keymap.json")
}

/// Overrides saved by the person: id -> accelerator, empty text = unbound.
fn load_overrides() -> HashMap<String, String> {
    fs::read(keymap_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, String>>(&bytes).ok())
        .unwrap_or_default()
}

fn save_overrides(overrides: &HashMap<String, String>) -> Result<(), String> {
    let path = keymap_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_vec_pretty(overrides).map_err(|e| e.to_string())?;
    // Write beside the file, then rename, so a crash never leaves half a file.
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, text).map_err(|e| e.to_string())?;
    fs::rename(&temp, &path).map_err(|e| e.to_string())
}

/// Splits `Ctrl+Shift+T` into its parts: (ctrl, alt, shift, meta, key).
/// `CmdOrCtrl` is Control here. The key is lower case; `None` when the text
/// has no key or a modifier name is unknown.
fn parse_accelerator(text: &str) -> Option<(bool, bool, bool, bool, String)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // "Ctrl++" names the plus key, which shares its cap with "=".
    let (head, last) = if let Some(head) = text.strip_suffix("++") {
        (head, "=".to_owned())
    } else {
        match text.rsplit_once('+') {
            Some((head, last)) if !last.is_empty() => (head, last.to_owned()),
            _ => ("", text.to_owned()),
        }
    };
    let (mut ctrl, mut alt, mut shift, mut meta) = (false, false, false, false);
    for token in head.split('+').filter(|token| !token.is_empty()) {
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "cmdorctrl" | "commandorcontrol" => ctrl = true,
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            "meta" | "super" | "cmd" | "command" | "win" => meta = true,
            _ => return None,
        }
    }
    let key = match last.as_str() {
        "Comma" => ",".to_owned(),
        "Period" => ".".to_owned(),
        "Minus" => "-".to_owned(),
        "Equal" | "Plus" => "=".to_owned(),
        "ArrowUp" => "up".to_owned(),
        "ArrowDown" => "down".to_owned(),
        "ArrowLeft" => "left".to_owned(),
        "ArrowRight" => "right".to_owned(),
        "Return" | "NumpadEnter" => "enter".to_owned(),
        "Esc" => "escape".to_owned(),
        other => {
            let code = other
                .strip_prefix("Key")
                .or_else(|| other.strip_prefix("Digit"))
                .filter(|rest| rest.chars().count() == 1);
            code.unwrap_or(other).to_ascii_lowercase()
        }
    };
    Some((ctrl, alt, shift, meta, key))
}

/// The one spelling two equal shortcuts share: `ctrl+shift+t`, `alt+left`.
pub fn canonical(text: &str) -> Option<String> {
    let (ctrl, alt, shift, meta, key) = parse_accelerator(text)?;
    let mut out = String::new();
    for (on, name) in [(ctrl, "ctrl+"), (alt, "alt+"), (shift, "shift+"), (meta, "meta+")] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(&key);
    Some(out)
}

/// Spells a canonical shortcut the way the upstream UI shows it: `Ctrl+Shift+T`.
fn display(canonical: &str) -> String {
    canonical
        .split('+')
        .map(|part| match part {
            "ctrl" => "Ctrl".to_owned(),
            "alt" => "Alt".to_owned(),
            "shift" => "Shift".to_owned(),
            "meta" => "Meta".to_owned(),
            "pagedown" => "PageDown".to_owned(),
            "pageup" => "PageUp".to_owned(),
            other => {
                let mut chars = other.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_uppercase().collect::<String>() + chars.as_str()
                })
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// The accelerator now bound to each command (canonical form, `None` when
/// unbound), defaults replaced by the person's choices.
fn resolved() -> Vec<(&'static ShellCommand, Option<String>)> {
    let overrides = load_overrides();
    COMMANDS
        .iter()
        .map(|command| {
            let text = overrides.get(command.id).map_or(command.keys, String::as_str);
            (command, canonical(text))
        })
        .collect()
}

/// What the window needs from the keymap, read once per change:
/// shortcut (canonical text, see [`canonical`]) -> command id, and
/// command id -> the text menus show (`Ctrl+Shift+T`).
pub fn shortcut_table() -> (HashMap<String, &'static str>, HashMap<&'static str, String>) {
    let mut keys = HashMap::new();
    let mut labels = HashMap::new();
    for (command, accel) in resolved() {
        if let Some(accel) = accel {
            labels.insert(command.id, display(&accel));
            keys.insert(accel, command.id);
        }
    }
    (keys, labels)
}

/// Can this shortcut be bound? Needs Ctrl or Alt, or be a function key, so a
/// bound key never types text.
fn bindable(canonical: &str) -> bool {
    let Some((ctrl, alt, _, meta, key)) = parse_accelerator(canonical) else {
        return false;
    };
    let function_key = key.len() >= 2
        && key.starts_with('f')
        && key[1..].chars().all(|ch| ch.is_ascii_digit());
    ctrl || alt || meta || function_key || key == "escape"
}

fn keymap_entries() -> Value {
    let overrides = load_overrides();
    Value::Array(
        resolved()
            .into_iter()
            .map(|(command, accel)| {
                json!({
                    "id": command.id,
                    "title": command.title,
                    "group": command.group,
                    "accelerator": accel.as_deref().map(display),
                    "default_accelerator": canonical(command.keys).as_deref().map(display),
                    "customizable": true,
                    "customized": overrides.contains_key(command.id),
                })
            })
            .collect(),
    )
}

fn keymap_changed() {
    let version = KEYMAP_VERSION.fetch_add(1, Ordering::Relaxed) + 1;
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit("aries:keymap-changed", json!({ "version": version }));
    }
}

fn keymap_bind(id: &str, accelerator: Option<&str>, replace: bool) -> Result<Value, String> {
    let Some(command) = COMMANDS.iter().find(|command| command.id == id) else {
        return Ok(json!({ "kind": "unavailable" }));
    };
    let mut overrides = load_overrides();
    let wanted = match accelerator.map(str::trim).filter(|text| !text.is_empty()) {
        None => None,
        Some(text) => {
            let Some(wanted) = canonical(text) else {
                return Ok(json!({ "kind": "invalid" }));
            };
            if RESERVED.contains(&wanted.as_str()) {
                return Ok(json!({ "kind": "reserved" }));
            }
            if !bindable(&wanted) {
                return Ok(json!({ "kind": "unbindable" }));
            }
            Some(wanted)
        }
    };
    if let Some(wanted) = &wanted
        && let Some((other, _)) = resolved()
            .into_iter()
            .find(|(other, accel)| other.id != id && accel.as_deref() == Some(wanted.as_str()))
    {
        if !replace {
            return Ok(json!({ "kind": "conflict", "command": other.id }));
        }
        // The other command loses its key in the same change.
        overrides.insert(other.id.to_owned(), String::new());
    }
    match wanted {
        Some(wanted) => {
            if canonical(command.keys).as_deref() == Some(wanted.as_str()) {
                overrides.remove(id);
            } else {
                overrides.insert(id.to_owned(), display(&wanted));
            }
        }
        None => {
            overrides.insert(id.to_owned(), String::new());
        }
    }
    save_overrides(&overrides)?;
    keymap_changed();
    Ok(json!({ "kind": "applied" }))
}

fn keymap_reset(id: Option<&str>) -> Result<Value, String> {
    let mut overrides = load_overrides();
    match id {
        Some(id) => {
            overrides.remove(id);
        }
        None => overrides.clear(),
    }
    save_overrides(&overrides)?;
    keymap_changed();
    Ok(Value::Bool(true))
}

// ---------------------------------------------------------------------------
// Suggestion sources
// ---------------------------------------------------------------------------

/// Returns (url, title) pairs that match a query, best first. The bookmark
/// and history stores (W10/W11) register one each at start-up; until they do,
/// the address bar has no stored bookmarks or history to suggest.
pub type SuggestionSource = fn(&str, usize) -> Vec<(String, String)>;

static BOOKMARK_SOURCE: OnceLock<SuggestionSource> = OnceLock::new();
static HISTORY_SOURCE: OnceLock<SuggestionSource> = OnceLock::new();

pub fn set_bookmark_source(source: SuggestionSource) {
    let _ = BOOKMARK_SOURCE.set(source);
}

pub fn set_history_source(source: SuggestionSource) {
    let _ = HISTORY_SOURCE.set(source);
}

/// Bookmarks matching `query`; `None` when no store is registered.
pub fn bookmark_matches(query: &str, limit: usize) -> Option<Vec<(String, String)>> {
    BOOKMARK_SOURCE.get().map(|source| source(query, limit))
}

/// Stored history matching `query`; `None` when no store is registered.
pub fn history_matches(query: &str, limit: usize) -> Option<Vec<(String, String)>> {
    HISTORY_SOURCE.get().map(|source| source(query, limit))
}

// ---------------------------------------------------------------------------
// Requests from pages to the window
// ---------------------------------------------------------------------------

static QUEUE: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Asks the window to run the command `id` (an upstream command id such as
/// `tab.new`, or one of the Aries-only ones in [`COMMANDS`]). The window polls
/// [`take_queued`] a few times a second.
pub fn queue_command(id: &str) {
    if let Ok(mut queue) = QUEUE.lock() {
        if queue.len() < 64 {
            queue.push_back(id.to_owned());
        }
    }
}

/// Commands pages asked for since the last call.
pub fn take_queued() -> Vec<String> {
    QUEUE
        .lock()
        .map(|mut queue| queue.drain(..).collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Profiles and private windows
// ---------------------------------------------------------------------------
//
// Aries runs one engine per process, so a profile is a profile folder and
// "switching" opens another Aries process on it (`aries --profile-dir DIR`).
// A private window is the same with a throw-away folder under the cache dir,
// deleted when that window's process exits.

fn profiles_root() -> PathBuf {
    crate::settings::config_dir().join("profiles")
}

fn private_root() -> PathBuf {
    crate::settings::cache_dir().join("private")
}

/// The `--profile-dir` this process was started with, if any.
fn own_profile_dir() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--profile-dir" {
            return args.next().map(PathBuf::from);
        }
    }
    None
}

/// Whether `dir` is a private window's throw-away profile folder.
pub fn is_private_profile(dir: &std::path::Path) -> bool {
    dir.starts_with(private_root())
}

/// Whether this window is a private one (its profile lives under the private root).
pub fn is_private() -> bool {
    own_profile_dir().is_some_and(|dir| dir.starts_with(private_root()))
}

#[derive(Clone)]
struct Profile {
    id: String,
    name: String,
    style: String,
    color: u64,
    symbol: u64,
    revision: u64,
}

impl Profile {
    fn view(&self, kind: &str) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "kind": kind,
            "avatar": {
                "style": self.style,
                "color": self.color,
                "symbol": self.symbol,
                "revision": self.revision,
            },
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "style": self.style,
            "color": self.color, "symbol": self.symbol, "revision": self.revision,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.as_str()?.to_owned(),
            name: value.get("name")?.as_str()?.to_owned(),
            style: value.get("style").and_then(Value::as_str).unwrap_or("initials").to_owned(),
            color: value.get("color").and_then(Value::as_u64).unwrap_or(0),
            symbol: value.get("symbol").and_then(Value::as_u64).unwrap_or(0),
            revision: value.get("revision").and_then(Value::as_u64).unwrap_or(0),
        })
    }
}

fn profiles_path() -> PathBuf {
    crate::settings::config_dir().join("profiles.json")
}

/// Saved profiles. The default profile (the one `aries` opens with no
/// `--profile-dir`) is always first and is never stored on disk.
fn load_profiles() -> Vec<Profile> {
    let mut list = vec![Profile {
        id: "default".into(),
        name: "Aries".into(),
        style: "initials".into(),
        color: 0,
        symbol: 0,
        revision: 0,
    }];
    let stored: Vec<Value> = fs::read(profiles_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    for value in &stored {
        let Some(profile) = Profile::from_json(value) else { continue };
        if profile.id == "default" {
            // Only the default profile's name and avatar are kept.
            list[0] = profile;
        } else if !list.iter().any(|existing| existing.id == profile.id) {
            list.push(profile);
        }
    }
    list
}

fn save_profiles(list: &[Profile]) -> Result<(), String> {
    let path = profiles_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let values: Vec<Value> = list.iter().map(Profile::to_json).collect();
    fs::write(&path, serde_json::to_vec_pretty(&values).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

/// The id of the profile this process runs: the one whose folder matches
/// `--profile-dir`, `default` without it.
fn current_profile_id() -> String {
    match own_profile_dir() {
        None => "default".into(),
        Some(dir) => dir
            .strip_prefix(profiles_root())
            .ok()
            .and_then(|rest| rest.components().next())
            .map_or_else(
                || "default".into(),
                |part| part.as_os_str().to_string_lossy().into_owned(),
            ),
    }
}

fn profile_dir(id: &str) -> PathBuf {
    profiles_root().join(id)
}

fn valid_profile_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
}

fn profiles_view() -> Value {
    let list = load_profiles();
    json!({
        "current": current_profile_id(),
        "private": is_private(),
        "private_tabs": null,
        "profiles": list.iter().map(|p| p.view(if p.id == "default" { "default" } else { "named" })).collect::<Vec<_>>(),
    })
}

fn profiles_changed() {
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit("aries:profiles", profiles_view());
    }
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{:x}{:x}", nanos, std::process::id())
}

fn avatar_fields(avatar: &Value) -> (String, u64, u64) {
    let style = avatar
        .get("style")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "initials" | "symbol"))
        .unwrap_or("initials")
        .to_owned();
    (
        style,
        avatar.get("color").and_then(Value::as_u64).unwrap_or(0).min(64),
        avatar.get("symbol").and_then(Value::as_u64).unwrap_or(0).min(64),
    )
}

fn clean_name(name: &str) -> Result<String, String> {
    let name: String = name.trim().chars().filter(|ch| !ch.is_control()).take(40).collect();
    if name.is_empty() { Err("name is empty".into()) } else { Ok(name) }
}

/// Starts another Aries process. `dir` is its profile folder (`None` = default).
fn spawn_aries(dir: Option<&Path>, url: Option<&str>) -> Result<std::process::Child, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new(exe);
    if let Some(dir) = dir {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        command.arg("--profile-dir").arg(dir);
    }
    if let Some(url) = url {
        command.arg(url);
    }
    command.spawn().map_err(|e| e.to_string())
}

/// Opens another window. The engine locks its profile folder, and one process
/// owns one engine, so a second window is a second Aries process on its own
/// short-lived profile folder (deleted when it exits). It shares the settings
/// file but not logins. Sharing the profile needs a second window inside this
/// process, which `host.rs` and `main.rs` would have to allow.
pub fn open_new_window(url: Option<&str>) -> Result<(), String> {
    spawn_disposable(&extra_root(), url)
}

/// Opens a private window: a new Aries process on a throw-away profile folder
/// that is deleted when the process exits.
pub fn open_private_window(url: Option<&str>) -> Result<(), String> {
    spawn_disposable(&private_root(), url)
}

fn extra_root() -> PathBuf {
    crate::settings::cache_dir().join("windows")
}

fn spawn_disposable(root: &Path, url: Option<&str>) -> Result<(), String> {
    sweep_old(root);
    let dir = root.join(unique_suffix());
    let mut child = spawn_aries(Some(&dir), url)?;
    std::thread::Builder::new()
        .name("aries-window-cleanup".into())
        .spawn(move || {
            let _ = child.wait();
            let _ = fs::remove_dir_all(&dir);
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Removes disposable folders left by a crashed or killed parent: anything not
/// touched for a day.
fn sweep_old(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 24 * 3600);
        if old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn profiles_create(args: &Value) -> Result<Value, String> {
    let name = clean_name(args.get("name").and_then(Value::as_str).unwrap_or(""))?;
    let (style, color, symbol) = avatar_fields(args.get("avatar").unwrap_or(&NULL));
    let mut list = load_profiles();
    let id = format!("p{}", unique_suffix());
    list.push(Profile { id: id.clone(), name, style, color, symbol, revision: 0 });
    save_profiles(&list)?;
    fs::create_dir_all(profile_dir(&id)).map_err(|e| e.to_string())?;
    profiles_changed();
    if args.get("andSwitch").and_then(Value::as_bool).unwrap_or(false) {
        spawn_aries(Some(&profile_dir(&id)), None)?;
    }
    Ok(accepted())
}

fn profiles_switch(id: &str) -> Result<Value, String> {
    if id == current_profile_id() {
        return Ok(accepted());
    }
    let list = load_profiles();
    if !list.iter().any(|p| p.id == id) {
        return Err("no such profile".into());
    }
    if id == "default" {
        spawn_aries(None, None)?;
    } else if valid_profile_id(id) {
        spawn_aries(Some(&profile_dir(id)), None)?;
    } else {
        return Err("invalid profile".into());
    }
    Ok(accepted())
}

fn profiles_delete(id: &str) -> Result<Value, String> {
    if id == "default" {
        return Err("the default profile cannot be deleted".into());
    }
    if id == current_profile_id() {
        return Err("close this profile's window first".into());
    }
    if !valid_profile_id(id) {
        return Err("invalid profile".into());
    }
    let mut list = load_profiles();
    let before = list.len();
    list.retain(|p| p.id != id);
    if list.len() == before {
        return Err("no such profile".into());
    }
    save_profiles(&list)?;
    // The folder is under profiles_root and the id is validated above.
    let _ = fs::remove_dir_all(profile_dir(id));
    profiles_changed();
    Ok(accepted())
}

fn edit_profile(id: &str, edit: impl FnOnce(&mut Profile) -> Result<(), String>) -> Result<Value, String> {
    let mut list = load_profiles();
    let profile = list.iter_mut().find(|p| p.id == id).ok_or("no such profile")?;
    edit(profile)?;
    profile.revision += 1;
    save_profiles(&list)?;
    profiles_changed();
    Ok(accepted())
}

fn accepted() -> Value {
    json!({ "operation_id": null, "accepted": true })
}

// ---------------------------------------------------------------------------
// Default browser (xdg)
// ---------------------------------------------------------------------------

const DESKTOP_ID: &str = "org.adrient.aries.desktop";

fn desktop_file() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("applications").join(DESKTOP_ID))
}

fn run_text(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn default_browser_state() -> Value {
    let is_default = run_text("xdg-settings", &["get", "default-web-browser"])
        .is_some_and(|name| name == DESKTOP_ID);
    // Asking works wherever xdg-settings exists; the launcher entry is
    // written on request.
    let can_request = run_text("xdg-settings", &["--version"]).is_some() && std::env::current_exe().is_ok();
    json!({ "is_default": is_default, "can_request": can_request })
}

fn default_browser_request() -> Result<Value, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = desktop_file().ok_or("no applications folder")?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // Exec paths with spaces must be quoted in a desktop entry.
    let exec = exe.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let entry = format!(
        "[Desktop Entry]\nVersion=1.0\nType=Application\nName=Aries\nGenericName=Web Browser\n\
         Comment=A light, fast browser by Adrient\nExec=\"{exec}\" %U\nTerminal=false\n\
         Categories=Network;WebBrowser;\nMimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;\n\
         StartupWMClass=org.adrient.aries\n"
    );
    fs::write(&path, entry).map_err(|e| e.to_string())?;
    let _ = Command::new("update-desktop-database").arg(path.parent().unwrap_or(Path::new("."))).output();
    let _ = Command::new("xdg-settings")
        .args(["set", "default-web-browser", DESKTOP_ID])
        .output();
    Ok(default_browser_state())
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

fn latest_logs() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(crate::crash_report::log_dir())
        .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    files.reverse();
    files
}

/// Hides what a bug report should not carry: the home folder and URL queries.
fn redact(text: &str) -> String {
    let home = dirs::home_dir().map(|p| p.to_string_lossy().into_owned());
    text.lines()
        .map(|line| {
            let mut line = match &home {
                Some(home) if !home.is_empty() => line.replace(home.as_str(), "~"),
                _ => line.to_owned(),
            };
            while let Some(start) = line.find('?') {
                let end = line[start..]
                    .find(char::is_whitespace)
                    .map_or(line.len(), |offset| start + offset);
                line.replace_range(start..end, "");
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn diagnostics_report() -> String {
    let mut out = format!(
        "Aries {}\nOS: {} {}\nPrivate window: {}\n\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        is_private(),
    );
    if let Some(path) = latest_logs().into_iter().find(|p| p.is_file()) {
        let text = fs::read_to_string(&path).unwrap_or_default();
        let tail: Vec<&str> = text.lines().rev().take(200).collect();
        out.push_str(&format!("Log {}:\n", path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())));
        out.push_str(&redact(&tail.into_iter().rev().collect::<Vec<_>>().join("\n")));
    } else {
        out.push_str("No log files yet.\n");
    }
    out
}

fn show_logs() -> bool {
    let dir = crate::crash_report::log_dir();
    let _ = fs::create_dir_all(&dir);
    Command::new("xdg-open").arg(dir).spawn().is_ok()
}

/// What `aries://crashes` lists: log files, newest first, with their tail.
fn crashes_view() -> Value {
    let files: Vec<Value> = latest_logs()
        .into_iter()
        .filter(|p| p.is_file())
        .take(20)
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap_or_default();
            let tail: Vec<&str> = text.lines().rev().take(60).collect();
            json!({
                "name": path.file_name().map(|n| n.to_string_lossy().into_owned()),
                "bytes": fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
                "crash": path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("crash")),
                "tail": redact(&tail.into_iter().rev().collect::<Vec<_>>().join("\n")),
            })
        })
        .collect();
    json!({ "dir": crate::crash_report::log_dir().to_string_lossy(), "files": files })
}

// ---------------------------------------------------------------------------
// Focus mode
// ---------------------------------------------------------------------------
//
// the upstream UI's focus mode: timed rounds with optional breaks. Aries keeps the
// session in memory and tells pages with `aries:focus`. Blocking the "shut"
// sites is the content blocker's job and is not done here.

struct FocusSession {
    phase: &'static str,
    started_at: u64,
    phase_started_at: u64,
    phase_ends_at: u64,
    minutes: u64,
    breaks: bool,
    rounds: u64,
    focused: u64,
    allowed: Vec<String>,
}

static FOCUS: Mutex<Option<FocusSession>> = Mutex::new(None);

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn focus_status(session: &Option<FocusSession>) -> Value {
    json!({
        "session": session.as_ref().map(|s| json!({
            "phase": s.phase,
            "started_at": s.started_at,
            "phase_started_at": s.phase_started_at,
            "phase_ends_at": s.phase_ends_at,
            "minutes": s.minutes,
            "breaks": s.breaks,
            "break_minutes": 5,
            "long_break_minutes": 15,
            "rounds": s.rounds,
            "focused": s.focused,
            "allowed": s.allowed,
        })),
        "shut": [],
    })
}

fn focus_advance(session: &mut FocusSession, now: u64) {
    if session.phase == "focus" {
        session.focused += now.saturating_sub(session.phase_started_at).min(session.minutes * 60);
        session.rounds += 1;
        if session.breaks {
            let long = session.rounds % 4 == 0;
            session.phase = if long { "long_break" } else { "break" };
            session.phase_started_at = now;
            session.phase_ends_at = now + if long { 15 * 60 } else { 5 * 60 };
            return;
        }
    }
    session.phase = "focus";
    session.phase_started_at = now;
    session.phase_ends_at = now + session.minutes * 60;
}

fn focus_control(control: &Value) -> Result<Value, String> {
    let mut guard = FOCUS.lock().map_err(|_| "focus state is unavailable")?;
    let now = now_secs();
    match control.get("kind").and_then(Value::as_str).unwrap_or("") {
        "start" => {
            let minutes = control.get("minutes").and_then(Value::as_u64).unwrap_or(25).clamp(1, 240);
            *guard = Some(FocusSession {
                phase: "focus",
                started_at: now,
                phase_started_at: now,
                phase_ends_at: now + minutes * 60,
                minutes,
                breaks: control.get("breaks").and_then(Value::as_bool).unwrap_or(false),
                rounds: 0,
                focused: 0,
                allowed: Vec::new(),
            });
        }
        "stop" => *guard = None,
        "skip" => {
            if let Some(session) = guard.as_mut() {
                focus_advance(session, now);
            }
        }
        "allow" => {
            let site = control.get("site").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            if let Some(session) = guard.as_mut()
                && !site.is_empty()
                && !session.allowed.contains(&site)
            {
                session.allowed.push(site);
            }
        }
        _ => return Err("unknown focus control".into()),
    }
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit("aries:focus", focus_status(&guard));
    }
    Ok(accepted())
}

// ---------------------------------------------------------------------------
// Aries-only info for the plain internal pages
// ---------------------------------------------------------------------------

fn about_view() -> Value {
    static START: OnceLock<u64> = OnceLock::new();
    let started = *START.get_or_init(now_secs);
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "exe": std::env::current_exe().ok().map(|p| p.to_string_lossy().into_owned()),
        "args": std::env::args().skip(1).collect::<Vec<_>>(),
        "profile": current_profile_id(),
        "profile_dir": own_profile_dir().map(|p| p.to_string_lossy().into_owned()),
        "private": is_private(),
        "config_dir": crate::settings::config_dir().to_string_lossy(),
        "cache_dir": crate::settings::cache_dir().to_string_lossy(),
        "log_dir": crate::crash_report::log_dir().to_string_lossy(),
        "page_process_started": started,
        "now": now_secs(),
        "sandbox": std::env::var("ARIES_SANDBOX").map_or_else(|_| "on".to_owned(), |v| if v == "0" { "off".into() } else { "on".into() }),
    })
}

/// Switches Aries reads from the environment or command line, with their
/// current values. Read-only: they take effect at launch.
fn flags_view() -> Value {
    const FLAGS: &[(&str, &str)] = &[
        ("ARIES_SANDBOX", "Set to 0 to turn off the file and syscall sandbox."),
        ("ARIES_TRACE", "info or debug: print the engine's timing events to the terminal."),
        ("ARIES_LAYOUT", "Layout engine switches for development."),
        ("ARIES_SCROLLBARS", "Scrollbar style override."),
        ("ARIES_REALTIME", "Realtime frame pacing override."),
        ("ARIES_DEBUG_ANIM", "Print animation debug output."),
        ("ARIES_DEBUG_MEDIA", "Print media pipeline debug output."),
        ("ARIES_BLOCK_PRIVATE_NETWORKS", "Refuse requests to private network addresses."),
        ("ARIES_BLOCK_HOST_FILE_ACCESS", "Refuse page access to host files."),
        ("ARIES_SANDBOX_EXTRA_READ", "Extra folders the sandbox may read."),
        ("ARIES_SANDBOX_EXTRA_WRITE", "Extra folders the sandbox may write."),
    ];
    json!({
        "env": FLAGS.iter().map(|(name, about)| json!({
            "name": name, "about": about, "value": std::env::var(name).ok(),
        })).collect::<Vec<_>>(),
        "arguments": [
            { "name": "--profile-dir DIR", "about": "Use this profile folder." },
            { "name": "--max-fps HZ", "about": "Cap the frame rate (0 = unlimited)." },
        ],
        "args": std::env::args().skip(1).collect::<Vec<_>>(),
    })
}

// ---------------------------------------------------------------------------
// PDF viewer support
// ---------------------------------------------------------------------------

const PDF_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Fetches a PDF for the built-in viewer page, which cannot read other sites'
/// files itself. Only http(s) and local `file:` PDFs; the content must start
/// with `%PDF`, so this cannot be used to read other local files.
fn pdf_fetch(url: &str) -> Result<Value, String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = match parsed.scheme() {
        "file" => {
            let path = parsed.to_file_path().map_err(|_| "bad file address".to_owned())?;
            if fs::metadata(&path).map_err(|e| e.to_string())?.len() > PDF_MAX_BYTES as u64 {
                return Err("file is too large".into());
            }
            fs::read(&path).map_err(|e| e.to_string())?
        }
        "http" | "https" => {
            let mut body = Vec::new();
            let mut easy = curl::easy::Easy::new();
            easy.url(parsed.as_str()).map_err(|e| e.to_string())?;
            easy.timeout(std::time::Duration::from_secs(60)).map_err(|e| e.to_string())?;
            easy.follow_location(true).map_err(|e| e.to_string())?;
            {
                let mut transfer = easy.transfer();
                transfer
                    .write_function(|data| {
                        if body.len() + data.len() > PDF_MAX_BYTES {
                            return Ok(0);
                        }
                        body.extend_from_slice(data);
                        Ok(data.len())
                    })
                    .map_err(|e| e.to_string())?;
                transfer.perform().map_err(|e| e.to_string())?;
            }
            if easy.response_code().map_err(|e| e.to_string())? != 200 {
                return Err("the server did not return the file".into());
            }
            body
        }
        _ => return Err("unsupported address".into()),
    };
    if !bytes.starts_with(b"%PDF") {
        return Err("this is not a PDF file".into());
    }
    Ok(json!({ "base64": STANDARD.encode(bytes) }))
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    Some(match command {
        // --- keymap -------------------------------------------------------
        "keymap_entries" => Ok(keymap_entries()),
        "keymap_bind" => match text("id") {
            Some(id) => keymap_bind(
                id,
                args.get("accelerator").and_then(Value::as_str),
                args.get("replace").and_then(Value::as_bool).unwrap_or(false),
            ),
            None => Err("missing id".into()),
        },
        "keymap_reset" => keymap_reset(text("id")),
        "keymap_record" => {
            RECORDING.store(args.get("active").and_then(Value::as_bool).unwrap_or(false), Ordering::Relaxed);
            Ok(Value::Bool(true))
        }
        // --- launcher: a global shortcut needs a desktop portal Aries does
        // not use; report it as not registered. The in-window palette
        // (command.palette) is the launcher.
        "launcher_trigger" | "launcher_set_double_tap" => Ok(json!({
            "shortcut": "Ctrl+Shift+P",
            "default_shortcut": "Ctrl+Shift+P",
            "registered": false,
            "editable": false,
            "double_tap": "off",
            "double_tap_supported": false,
            "accessibility": false,
        })),
        "launcher_record_shortcut" | "launcher_open_accessibility" => Ok(Value::Null),
        // --- profiles -----------------------------------------------------
        "profiles_get" => Ok(profiles_view()),
        "profiles_create" => profiles_create(args),
        "profiles_switch" => text("profile").map_or_else(|| Err("missing profile".into()), profiles_switch),
        "profiles_delete" => text("profile").map_or_else(|| Err("missing profile".into()), profiles_delete),
        "profiles_rename" => match (text("profile"), text("name")) {
            (Some(id), Some(name)) => clean_name(name).and_then(|name| {
                edit_profile(id, |p| {
                    p.name = name;
                    Ok(())
                })
            }),
            _ => Err("missing profile or name".into()),
        },
        "profile_rename" => clean_name(text("name").unwrap_or("")).and_then(|name| {
            edit_profile(&current_profile_id(), |p| {
                p.name = name;
                Ok(())
            })
        }),
        "profiles_set_avatar" => match text("profile") {
            Some(id) => {
                let (style, color, symbol) = avatar_fields(args.get("avatar").unwrap_or(&NULL));
                edit_profile(id, |p| {
                    p.style = style;
                    p.color = color;
                    p.symbol = symbol;
                    Ok(())
                })
            }
            None => Err("missing profile".into()),
        },
        // Picking a photo needs a native file dialog; the initials and symbol
        // styles work without one.
        "profile_avatar_pick" => Ok(json!({ "kind": "unsupported" })),
        // --- default browser, diagnostics, focus ---------------------------
        "default_browser_status" => Ok(default_browser_state()),
        "default_browser_request" => default_browser_request(),
        "diagnostics_show_logs" => Ok(Value::Bool(show_logs())),
        "diagnostics_report" => Ok(Value::String(diagnostics_report())),
        "focus_control" => focus_control(args.get("control").unwrap_or(&NULL)),
        // --- aries:// pages -------------------------------------------------
        "pdf_fetch" => text("url").map_or_else(|| Err("missing url".into()), pdf_fetch),
        "aries_about" => Ok(about_view()),
        "aries_flags" => Ok(flags_view()),
        "aries_crashes" => Ok(crashes_view()),
        "aries_command" => match text("id") {
            Some(id) if COMMANDS.iter().any(|c| c.id == id) => {
                queue_command(id);
                Ok(accepted())
            }
            _ => Err("unknown command".into()),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accelerators_compare_by_meaning() {
        assert_eq!(canonical("CmdOrCtrl+Shift+T"), canonical("Shift+Ctrl+t"));
        assert_eq!(canonical("Ctrl+PageUp").as_deref(), Some("ctrl+pageup"));
        assert_eq!(canonical("Ctrl++").as_deref(), Some("ctrl+="));
        assert_eq!(canonical("Ctrl+KeyL"), canonical("Ctrl+L"));
        assert!(canonical("Hyper+R").is_none());
        assert_eq!(display("ctrl+shift+pagedown"), "Ctrl+Shift+PageDown");
    }

    #[test]
    fn defaults_do_not_collide() {
        let mut seen = HashMap::new();
        for command in COMMANDS {
            if let Some(accel) = canonical(command.keys) {
                assert!(
                    seen.insert(accel.clone(), command.id).is_none(),
                    "{accel} is bound twice"
                );
                assert!(bindable(&accel), "{} is not bindable", command.id);
            }
        }
    }

    #[test]
    fn plain_letters_cannot_be_bound() {
        assert!(!bindable("t"));
        assert!(!bindable("shift+t"));
        assert!(bindable("f5"));
        assert!(bindable("alt+left"));
    }

    #[test]
    fn redaction_drops_query_strings() {
        assert_eq!(redact("GET https://a.test/x?token=1 ok"), "GET https://a.test/x ok");
    }
}
