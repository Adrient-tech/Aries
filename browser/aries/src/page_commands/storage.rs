//! W10: browser data import and export for the built-in pages, and the shared
//! handle to the data stores (`aries-stores`).
//!
//! Commands: `import_sources`, `import_start`, `import_cancel`,
//! `import_open_permission`, `export_browser_data`. Shapes follow the upstream UI's
//! `ImportSourceView`, `ImportJobView` and `ExportOutcomeView`; progress goes
//! to pages as the `aries:import-progress` event.
//!
//! Other code reaches the stores through [`stores`], and records navigation
//! with [`record_visit`] / [`set_page_title`] (both do nothing when the
//! database could not be opened, so browsing never fails because of history).

use std::path::Path;
use std::sync::{Arc, OnceLock};

use aries_browser_profile::BrowserProfile;
use aries_stores::export;
use aries_stores::import::Locations;
use aries_stores::import::job::{ImportManager, JobView, Kind, Notify, Targets, sources};
use aries_stores::import::passwords::PasswordSink;
use aries_stores::{Stores, Transition};
use serde_json::{Value, json};

use super::Answer;

static STORES: OnceLock<Option<Stores>> = OnceLock::new();
static MANAGER: OnceLock<ImportManager> = OnceLock::new();
static PASSWORD_SINK: OnceLock<Arc<dyn PasswordSink>> = OnceLock::new();
/// The Aries profile cookie imports write into, opened once and held for as
/// long as the window runs. Held open (not just a path) so an import never
/// has to lock the destination profile a second time while Aries itself is
/// running: see `aries_cookie_import::import_into_partition`.
static COOKIE_PROFILE: OnceLock<Option<Arc<BrowserProfile>>> = OnceLock::new();

/// The data stores, opened on first use in the Aries config directory
/// (`aries-stores.sqlite3`). `None` if the file cannot be opened.
pub fn stores() -> Option<&'static Stores> {
    STORES
        .get_or_init(|| {
            let dir = crate::settings::config_dir();
            match Stores::open(&dir) {
                Ok(stores) => {
                    // Start-up housekeeping (see the aries-stores crate docs).
                    let now = aries_stores::now();
                    let _ = stores.downloads.fail_interrupted();
                    let _ = stores.hsts.purge_expired(now);
                    let _ = stores.history.refresh_frecency();
                    Some(stores)
                }
                Err(error) => {
                    eprintln!("aries: could not open {}: {error}", dir.display());
                    None
                }
            }
        })
        .as_ref()
}

/// The password manager (W12) calls this once at start-up so imported logins
/// have somewhere to go. Without it the passwords kind is skipped.
pub fn register_password_sink(sink: Arc<dyn PasswordSink>) {
    let _ = PASSWORD_SINK.set(sink);
}

/// The Aries profile that receives imported cookies, opened once and shared
/// from here. **No other code should call `BrowserProfile::open` on the same
/// directory**: the profile lock (`BrowserProfileLock::acquire`) is a plain
/// exclusive file lock with no re-entrancy, so a second `open` call on the
/// same directory -- even from the same process -- fails. If something else
/// (sandboxing, startup) comes to own opening the Aries profile before this
/// module runs, change that owner to call [`cookie_profile`] (or move this
/// `OnceLock` next to it) instead of opening a second handle; do not add a
/// second `BrowserProfile::open` call anywhere else.
///
/// Call once at start-up with the profile directory. If opening fails (most
/// likely something else already has this profile open), the cookies import
/// kind is skipped rather than panicking; every other store and feature here
/// works independently of this (it is its own `aries-stores.sqlite3`, opened
/// separately by [`stores`]).
pub fn open_cookie_profile(dir: &Path) -> Result<(), String> {
    let profile = BrowserProfile::open(dir).map_err(|error| error.to_string())?;
    let _ = COOKIE_PROFILE.set(Some(Arc::new(profile)));
    Ok(())
}

fn cookie_profile() -> Option<Arc<BrowserProfile>> {
    COOKIE_PROFILE.get().cloned().flatten()
}

/// Records a committed navigation in history. Call from the navigation
/// handler for non-private tabs only. `typed` is true when the address came
/// from the address bar.
pub fn record_visit(url: &str, title: &str, typed: bool) {
    let Some(stores) = stores() else { return };
    let transition = if typed { Transition::Typed } else { Transition::Link };
    let title = (!title.is_empty()).then_some(title);
    // Pages that are not plain web pages are refused by the store; that is fine.
    let _ = stores
        .history
        .record_visit(url, title, transition, aries_stores::now(), None);
}

/// Updates the title of a page already in history.
pub fn set_page_title(url: &str, title: &str) {
    if let Some(stores) = stores() {
        let _ = stores.history.set_title(url, title);
    }
}

fn manager() -> &'static ImportManager {
    MANAGER.get_or_init(ImportManager::new)
}

fn emit_progress(view: &JobView) {
    if let (Some(pages), Ok(payload)) = (crate::internal_pages::global(), serde_json::to_value(view)) {
        pages.emit("aries:import-progress", payload);
    }
}

fn parse_kinds(value: &Value) -> Result<Vec<Kind>, String> {
    let list = value.as_array().ok_or("kinds must be a list")?;
    list.iter()
        .map(|item| serde_json::from_value::<Kind>(item.clone()).map_err(|_| "unknown import kind".to_owned()))
        .collect()
}

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing `{name}`"))
}

/// Writes the export where the person chose in the save dialog. The page
/// command thread waits for the window's dialog (see
/// `internal_pages::choose_save_path`). Answers `saved`, `failed`, or
/// `canceled` (the page shows nothing for that one).
fn export_data(kind: &str) -> &'static str {
    let Some(stores) = stores() else { return "failed" };
    let (name, body) = match kind {
        "bookmarks" => ("aries-bookmarks.html", export::bookmarks_html(&stores.bookmarks)),
        "history" => ("aries-history.csv", export::history_csv(&stores.history)),
        _ => return "failed",
    };
    let Ok(body) = body else { return "failed" };
    let path = match crate::internal_pages::choose_save_path(name) {
        Ok(Some(path)) => path,
        Ok(None) => return "canceled",
        Err(error) => {
            eprintln!("Aries: export dialog: {error}");
            return "failed";
        }
    };
    // The dialog already asked about replacing an existing file.
    match std::fs::write(&path, body.as_bytes()) {
        Ok(()) => "saved",
        Err(error) => {
            eprintln!("Aries: could not write {}: {error}", path.display());
            "failed"
        }
    }
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    match command {
        "import_sources" => Some(Ok(match Locations::from_env() {
            Some(locations) => json!(sources(&locations)),
            None => json!([]),
        })),
        "import_start" => Some((|| -> Result<Value, String> {
            let source = text(args, "source")?;
            let profile = text(args, "profile")?;
            let kinds = parse_kinds(args.get("kinds").unwrap_or(&Value::Null))?;
            let locations = Locations::from_env().ok_or("home directory is unknown")?;
            let stores = stores().ok_or("the data store could not be opened")?.clone();
            let targets = Targets {
                stores,
                passwords: PASSWORD_SINK.get().cloned(),
                cookie_profile: cookie_profile(),
            };
            let notify: Notify = Arc::new(emit_progress);
            let started = manager().start(locations, targets, source, profile, &kinds, notify);
            if started && let Some(view) = manager().view() {
                emit_progress(&view);
            }
            Ok(json!(started))
        })()),
        "import_cancel" => Some(Ok(json!(manager().cancel()))),
        // Linux needs no permission grant to read another browser's profile.
        "import_open_permission" => Some(Ok(json!(false))),
        "export_browser_data" => Some(text(args, "kind").map(|kind| json!(export_data(kind)))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_parse_by_name_and_reject_others() {
        assert_eq!(
            parse_kinds(&json!(["bookmarks", "history", "essentials"])).unwrap(),
            [Kind::Bookmarks, Kind::History, Kind::Essentials]
        );
        assert!(parse_kinds(&json!(["bookmarks", "mail"])).is_err());
        assert!(parse_kinds(&json!("history")).is_err());
    }

    #[test]
    fn other_areas_are_not_answered() {
        assert!(handle("tabs_list", &Value::Null).is_none());
        assert_eq!(handle("import_cancel", &Value::Null).unwrap().unwrap(), json!(false));
        assert_eq!(handle("import_open_permission", &json!({"source": "chrome"})).unwrap().unwrap(), json!(false));
    }
}
