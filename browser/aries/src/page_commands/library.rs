//! Page commands for the library area: tabs, spaces, essentials, history and
//! bookmarks (W11). See `page_commands/mod.rs`.
//!
//! Handlers run on a page-server thread and never touch GPUI. Work for the
//! window goes through [`WindowRequest`]s: each browser window registers a
//! channel here ([`register_window`]) and drains it on the UI thread
//! (`browser/library.rs`). History and bookmark reads go straight to the
//! `aries-stores` crate (W10), through the small adapter in [`store`]; that
//! adapter is the only place that names the crate's types, so a change in its
//! API is fixed there.
//!
//! The shapes follow the upstream UI's `shared/ipc/bindings.ts` (`HistoryCall`,
//! `BookmarkCall`, `OperationAdmission`). Ported from the upstream UI (MPL-2.0).

use std::{
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::Answer;

// --- window requests -------------------------------------------------------

/// Look of a space as the pages send it (`SpaceLookInputV1`).
#[derive(Clone, Debug, Default)]
pub struct SpaceLook {
    /// Emoji text when the page chose an emoji icon.
    pub icon: Option<String>,
    /// Avatar hue, 0..360.
    pub hue: u16,
}

/// What a page (or another window) asks one browser window to do. Tab ids are
/// the window's own `TabId`s (`u64`).
#[derive(Clone, Debug)]
pub enum WindowRequest {
    Activate(u64),
    Close(u64),
    Back(u64),
    Forward(u64),
    Reload(u64),
    Navigate { id: u64, input: String },
    Open,
    SetEssential { id: u64, essential: bool },
    EssentialKeep(String),
    EssentialRelease(String),
    SetMuted { id: u64, muted: bool },
    /// Opens the tab's context menu at window position (x, y) in logical px.
    TabMenu { id: u64, x: Option<f64>, y: Option<f64> },
    /// The tab was dropped outside every window: move it to a window of its own.
    DropTab { id: u64, x: Option<f64>, y: Option<f64> },
    SpaceCreate { name: String, look: SpaceLook },
    SpaceUpdate { id: u32, name: String, look: SpaceLook },
    SpaceDelete(u32),
    SpaceReorder { id: u32, before: Option<u32> },
    SpaceSwitch(u32),
    SpaceStep(i32),
    SpaceMoveTab { tab: u64, space: u32 },
    SpacesMenu { x: Option<f64>, y: Option<f64> },
    /// Reopens a recently closed tab; 0 is the newest.
    ReopenClosed(usize),
    /// Bookmarks changed: reload the bookmark bar and the star.
    BookmarksChanged,
    /// From another window: a tab was dragged here, so close it there.
    CloseForeign(u64),
    /// Show the active tab and `other` side by side (`other` on the right).
    Split { other: u64 },
    /// End the split view.
    Unsplit,
}

struct Slot {
    serial: u64,
    sender: mpsc::UnboundedSender<WindowRequest>,
}

static WINDOWS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());
static NEXT_SERIAL: AtomicU64 = AtomicU64::new(1);
/// Serial of the window the user touched last; page requests go there.
static ACTIVE: AtomicU64 = AtomicU64::new(0);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A browser window announces itself. Returns its serial and the receiver of
/// requests for it.
pub fn register_window() -> (u64, mpsc::UnboundedReceiver<WindowRequest>) {
    let serial = NEXT_SERIAL.fetch_add(1, Ordering::Relaxed);
    let (sender, receiver) = mpsc::unbounded_channel();
    lock(&WINDOWS).push(Slot { serial, sender });
    let _ = ACTIVE.compare_exchange(0, serial, Ordering::Relaxed, Ordering::Relaxed);
    (serial, receiver)
}

/// A window is gone.
pub fn unregister_window(serial: u64) {
    lock(&WINDOWS).retain(|slot| slot.serial != serial);
    let _ = ACTIVE.compare_exchange(serial, 0, Ordering::Relaxed, Ordering::Relaxed);
}

/// The window with this serial is the one the user is working in.
pub fn note_active(serial: u64) {
    ACTIVE.store(serial, Ordering::Relaxed);
}

/// Sends a request to one window. False when it is gone.
pub fn send_to(serial: u64, request: WindowRequest) -> bool {
    lock(&WINDOWS)
        .iter()
        .find(|slot| slot.serial == serial)
        .is_some_and(|slot| slot.sender.send(request).is_ok())
}

/// Sends a request to the window the user worked in last (or the first one).
pub fn send_active(request: WindowRequest) -> bool {
    let windows = lock(&WINDOWS);
    let wanted = ACTIVE.load(Ordering::Relaxed);
    windows
        .iter()
        .find(|slot| slot.serial == wanted)
        .or_else(|| windows.first())
        .is_some_and(|slot| slot.sender.send(request).is_ok())
}

/// Sends a request to every window (bookmark changes).
pub fn send_all(request: &WindowRequest) {
    for slot in lock(&WINDOWS).iter() {
        let _ = slot.sender.send(request.clone());
    }
}

// --- new windows -----------------------------------------------------------

type WindowOpener = Box<dyn Fn(String) + Send + Sync>;

static OPENER: std::sync::OnceLock<WindowOpener> = std::sync::OnceLock::new();

/// The app registers how to open a new browser window showing `url` (W13).
/// Until it does, a tab cannot be moved to a window of its own.
pub fn set_window_opener(open: impl Fn(String) + Send + Sync + 'static) {
    let _ = OPENER.set(Box::new(open));
}

/// Opens a new window on `url`. False when the app never registered an opener.
pub fn open_new_window(url: String) -> bool {
    match OPENER.get() {
        Some(open) => {
            open(url);
            true
        }
        None => false,
    }
}

// --- recently closed tabs --------------------------------------------------

/// A closed tab as the history page lists it.
#[derive(Clone, Debug)]
pub struct ClosedEntry {
    /// Position counted from the newest closed tab (0 is the newest).
    pub index: usize,
    pub url: String,
    pub title: String,
}

static CLOSED: Mutex<Vec<ClosedEntry>> = Mutex::new(Vec::new());

/// The window publishes its recently closed tabs, newest first.
pub fn publish_closed(entries: Vec<ClosedEntry>) {
    *lock(&CLOSED) = entries;
}

// --- store adapter ---------------------------------------------------------

/// A bookmark or folder.
#[derive(Clone, Debug)]
pub struct Link {
    pub id: i64,
    pub parent: Option<i64>,
    pub title: String,
    /// `None` for a folder.
    pub url: Option<String>,
    pub children: usize,
}

/// One history visit.
#[derive(Clone, Debug)]
pub struct Visit {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visited_at: i64,
}

/// A most-visited site.
#[derive(Clone, Debug)]
pub struct TopSite {
    pub url: String,
    pub title: String,
}

/// Everything here talks to `aries_stores` (engine/storage/aries-stores).
/// Bookmarks use the store's folder ids; the top level shown to pages and the
/// bar is the store's root folder (`ROOT_ID`), reported as "no folder".
pub mod store {
    use aries_stores::{Bookmark, ROOT_ID, SearchOrder, Stores};

    use super::{Link, TopSite, Visit};

    /// The stores shared with the import and history code (`storage::stores`),
    /// so the whole app uses one database handle.
    fn stores() -> Result<&'static Stores, String> {
        crate::page_commands::storage::stores()
            .ok_or_else(|| "the browser data could not be opened".to_owned())
    }

    fn folder(id: Option<i64>) -> i64 {
        id.unwrap_or(ROOT_ID)
    }

    fn link(store: &Stores, bookmark: Bookmark) -> Link {
        let children = if bookmark.is_folder {
            store.bookmarks.children(bookmark.id).map_or(0, |c| c.len())
        } else {
            0
        };
        Link {
            id: bookmark.id,
            parent: bookmark.parent_id.filter(|p| *p != ROOT_ID),
            title: bookmark.title,
            url: if bookmark.is_folder { None } else { bookmark.url },
            children,
        }
    }

    /// History newest first. `before` is the `visited_at` of the last row
    /// already seen. With a query, each address appears once.
    pub fn visits(
        query: &str,
        since: Option<i64>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Visit>, String> {
        let stores = stores()?;
        let since = since.unwrap_or(i64::MIN);
        let rows: Vec<Visit> = if query.trim().is_empty() {
            stores
                .history
                .recent_visits(limit, before)
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|v| Visit {
                    id: v.visit_id,
                    url: v.url,
                    title: v.title,
                    visited_at: v.visited_at,
                })
                .collect()
        } else {
            let mut found = stores
                .history
                .search(query, 2000, SearchOrder::Recent)
                .map_err(|e| e.to_string())?;
            found.retain(|e| before.is_none_or(|b| e.last_visit < b));
            found
                .into_iter()
                .take(limit)
                .map(|e| Visit {
                    id: e.id,
                    url: e.url,
                    title: e.title,
                    visited_at: e.last_visit,
                })
                .collect()
        };
        Ok(rows.into_iter().take_while(|v| v.visited_at >= since).collect())
    }

    pub fn forget(urls: &[String]) -> Result<usize, String> {
        let stores = stores()?;
        for url in urls {
            stores.history.delete_url(url).map_err(|e| e.to_string())?;
        }
        Ok(urls.len())
    }

    pub fn clear_since(since: Option<i64>) -> Result<usize, String> {
        let stores = stores()?;
        match since {
            None => stores.history.clear(),
            Some(from) => stores.history.delete_range(from, aries_stores::now()),
        }
        .map(|()| 0)
        .map_err(|e| e.to_string())
    }

    pub fn top_sites(limit: usize) -> Vec<TopSite> {
        let Ok(stores) = stores() else {
            return Vec::new();
        };
        stores
            .history
            .top_sites(limit)
            .map(|sites| {
                sites
                    .into_iter()
                    .map(|s| TopSite {
                        url: s.url,
                        title: s.title,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn list(parent: Option<i64>) -> Result<Vec<Link>, String> {
        let stores = stores()?;
        Ok(stores
            .bookmarks
            .children(folder(parent))
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|b| link(stores, b))
            .collect())
    }

    /// Folders from the top level down to `parent`, `parent` last.
    pub fn path(parent: Option<i64>) -> Result<Vec<(i64, String)>, String> {
        let stores = stores()?;
        let mut path = Vec::new();
        let mut at = folder(parent);
        while at != ROOT_ID && path.len() < 64 {
            let Some(found) = stores.bookmarks.get(at).map_err(|e| e.to_string())? else {
                break;
            };
            path.push((found.id, found.title));
            at = found.parent_id.unwrap_or(ROOT_ID);
        }
        path.reverse();
        Ok(path)
    }

    /// The folder that holds `id`; `None` for the top level.
    pub fn folder_of(id: i64) -> Result<Option<i64>, String> {
        let found = stores()?.bookmarks.get(id).map_err(|e| e.to_string())?;
        Ok(found.and_then(|b| b.parent_id).filter(|p| *p != ROOT_ID))
    }

    pub fn search(query: &str, limit: usize) -> Result<Vec<Link>, String> {
        let stores = stores()?;
        Ok(stores
            .bookmarks
            .search(query, limit)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|b| link(stores, b))
            .collect())
    }

    pub fn add_folder(parent: Option<i64>, title: &str) -> Result<i64, String> {
        stores()?
            .bookmarks
            .add_folder(folder(parent), title)
            .map_err(|e| e.to_string())
    }

    pub fn add_link(parent: Option<i64>, title: &str, url: &str) -> Result<i64, String> {
        stores()?
            .bookmarks
            .add_link(folder(parent), title, url)
            .map_err(|e| e.to_string())
    }

    pub fn rename(id: i64, title: &str) -> Result<(), String> {
        stores()?.bookmarks.rename(id, title).map_err(|e| e.to_string())
    }

    pub fn move_to(id: i64, parent: Option<i64>, index: usize) -> Result<(), String> {
        stores()?
            .bookmarks
            .move_to(id, folder(parent), index)
            .map_err(|e| e.to_string())
    }

    pub fn remove(id: i64) -> Result<(), String> {
        stores()?.bookmarks.remove(id).map_err(|e| e.to_string())
    }

    /// The first bookmark of an address, in any folder.
    pub fn find_url(url: &str) -> Option<Link> {
        let stores = stores().ok()?;
        let found = stores.bookmarks.find_by_url(url).ok()?.into_iter().next()?;
        Some(link(stores, found))
    }
}

// --- command handling ------------------------------------------------------

fn admission(accepted: bool) -> Value {
    json!({ "operation_id": null, "accepted": accepted })
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing argument: {name}"))
}

/// A tab id sent as a decimal string.
fn tab_arg(args: &Value, name: &str) -> Result<u64, String> {
    str_arg(args, name)?
        .parse()
        .map_err(|_| format!("invalid {name}"))
}

fn space_arg(args: &Value, name: &str) -> Result<u32, String> {
    str_arg(args, name)?
        .parse()
        .map_err(|_| format!("invalid {name}"))
}

fn opt_f64(args: &Value, name: &str) -> Option<f64> {
    args.get(name).and_then(Value::as_f64)
}

fn look_arg(args: &Value) -> SpaceLook {
    let look = args.get("look");
    let icon = look
        .and_then(|look| look.get("icon"))
        .filter(|icon| icon.get("kind").and_then(Value::as_str) == Some("emoji"))
        .and_then(|icon| icon.get("text"))
        .and_then(Value::as_str)
        .map(|text| text.chars().take(8).collect());
    let hue = look
        .and_then(|look| look.get("color"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(360) as u16;
    SpaceLook { icon, hue }
}

fn send(request: WindowRequest) -> Answer {
    Some(Ok(admission(send_active(request))))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    match command {
        // Tabs. The tab model lives in the window; these ask it.
        "tabs_activate" => tab_arg(args, "id").map_or_else(|e| Some(Err(e)), |id| send(WindowRequest::Activate(id))),
        "tabs_close" => tab_arg(args, "id").map_or_else(|e| Some(Err(e)), |id| send(WindowRequest::Close(id))),
        "tabs_back" => tab_arg(args, "id").map_or_else(|e| Some(Err(e)), |id| send(WindowRequest::Back(id))),
        "tabs_forward" => tab_arg(args, "id").map_or_else(|e| Some(Err(e)), |id| send(WindowRequest::Forward(id))),
        "tabs_reload" => tab_arg(args, "id").map_or_else(|e| Some(Err(e)), |id| send(WindowRequest::Reload(id))),
        "tabs_open" => send(WindowRequest::Open),
        "tabs_navigate" => {
            let id = match tab_arg(args, "id") {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            let input = match str_arg(args, "input") {
                Ok(input) if input.len() <= 4096 => input.to_owned(),
                Ok(_) => return Some(Err("address too long".into())),
                Err(e) => return Some(Err(e)),
            };
            send(WindowRequest::Navigate { id, input })
        }
        "tabs_set_essential" => {
            let id = match tab_arg(args, "id") {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            let essential = args.get("essential").and_then(Value::as_bool).unwrap_or(false);
            send(WindowRequest::SetEssential { id, essential })
        }
        // Split view: two tabs side by side (browser/split_glue.rs).
        "tabs_split" => tab_arg(args, "other").map_or_else(|e| Some(Err(e)), |other| send(WindowRequest::Split { other })),
        "tabs_unsplit" | "tabs_leave_split" => send(WindowRequest::Unsplit),
        "tab_set_muted" => {
            let id = match tab_arg(args, "id") {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            let muted = args.get("muted").and_then(Value::as_bool).unwrap_or(false);
            send(WindowRequest::SetMuted { id, muted })
        }
        "tab_menu_popup" => {
            let id = match tab_arg(args, "id") {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            let x = opt_f64(args, "x");
            let y = opt_f64(args, "y");
            Some(Ok(Value::Bool(send_active(WindowRequest::TabMenu { id, x, y }))))
        }
        "tab_drop" => {
            let id = match tab_arg(args, "id") {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            send(WindowRequest::DropTab {
                id,
                x: opt_f64(args, "x"),
                y: opt_f64(args, "y"),
            })
        }
        // Essentials (sites kept at the start of the strip).
        "essentials_keep" => match str_arg(args, "site") {
            Ok(site) => send(WindowRequest::EssentialKeep(site.to_owned())),
            Err(e) => Some(Err(e)),
        },
        "essentials_release" => match str_arg(args, "site") {
            Ok(site) => send(WindowRequest::EssentialRelease(site.to_owned())),
            Err(e) => Some(Err(e)),
        },
        // Spaces.
        "spaces_create" => {
            let name = match str_arg(args, "name") {
                Ok(name) => name.chars().take(60).collect(),
                Err(e) => return Some(Err(e)),
            };
            send(WindowRequest::SpaceCreate { name, look: look_arg(args) })
        }
        "spaces_update" => {
            let (id, name) = match (space_arg(args, "space"), str_arg(args, "name")) {
                (Ok(id), Ok(name)) => (id, name.chars().take(60).collect()),
                (Err(e), _) | (_, Err(e)) => return Some(Err(e)),
            };
            send(WindowRequest::SpaceUpdate { id, name, look: look_arg(args) })
        }
        "spaces_delete" => space_arg(args, "space").map_or_else(|e| Some(Err(e)), |id| send(WindowRequest::SpaceDelete(id))),
        "spaces_switch" => space_arg(args, "space").map_or_else(|e| Some(Err(e)), |id| send(WindowRequest::SpaceSwitch(id))),
        "spaces_reorder" => {
            let id = match space_arg(args, "space") {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            let before = args
                .get("before")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok());
            send(WindowRequest::SpaceReorder { id, before })
        }
        "spaces_step" => {
            let step = args.get("step").and_then(Value::as_i64).unwrap_or(0).clamp(-64, 64) as i32;
            send(WindowRequest::SpaceStep(step))
        }
        "spaces_move_tab" => match (tab_arg(args, "tab"), space_arg(args, "space")) {
            (Ok(tab), Ok(space)) => send(WindowRequest::SpaceMoveTab { tab, space }),
            (Err(e), _) | (_, Err(e)) => Some(Err(e)),
        },
        "spaces_menu_popup" => Some(Ok(Value::Bool(send_active(WindowRequest::SpacesMenu {
            x: opt_f64(args, "x"),
            y: opt_f64(args, "y"),
        })))),
        // Menus the upstream UI pages ask the shell to pop up. Aries draws these
        // in the window; for the history and bookmark lists the page keeps its
        // own row actions, so there is nothing to open natively.
        "history_menu_popup" | "bookmark_menu_popup" => Some(Ok(Value::Bool(false))),
        "history_call" => Some(history_call(args)),
        "bookmark_call" => Some(bookmark_call(args)),
        _ => None,
    }
}

// --- history ---------------------------------------------------------------

const HISTORY_PAGE_MAX: usize = 200;

fn history_call(args: &Value) -> Result<Value, String> {
    let call = args.get("call").ok_or("missing argument: call")?;
    let kind = call.get("kind").and_then(Value::as_str).unwrap_or("");
    let range_start = |range: &str| -> Result<Option<i64>, String> {
        match range {
            "hour" => Ok(Some(unix_now() - 3_600)),
            "day" => Ok(Some(unix_now() - 86_400)),
            "week" => Ok(Some(unix_now() - 7 * 86_400)),
            "everything" => Ok(None),
            _ => Err("invalid".into()),
        }
    };
    let error = |name: &str| -> Result<Value, String> {
        Ok(json!({ "kind": "error", "error": name }))
    };
    match kind {
        "page" => {
            let query = call.get("query").and_then(Value::as_str).unwrap_or("");
            if query.len() > 512 {
                return error("invalid");
            }
            let range = call.get("range").and_then(Value::as_str).unwrap_or("everything");
            let Ok(since) = range_start(range) else {
                return error("invalid");
            };
            let before = call
                .get("before")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok());
            let limit = call
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, HISTORY_PAGE_MAX as u64) as usize;
            // Ask for one more row than needed to learn whether another page exists.
            match store::visits(query, since, before, limit + 1) {
                Ok(mut rows) => {
                    let more = rows.len() > limit;
                    rows.truncate(limit);
                    let next = more.then(|| rows.last().map(|v| v.visited_at.to_string())).flatten();
                    let visits: Vec<Value> = rows
                        .into_iter()
                        .map(|v| {
                            json!({
                                "id": v.id.to_string(),
                                "url": v.url,
                                "title": v.title,
                                "visited_at": v.visited_at.to_string(),
                                "icon": null,
                            })
                        })
                        .collect();
                    Ok(json!({ "kind": "page", "visits": visits, "next": next }))
                }
                Err(_) => error("unavailable"),
            }
        }
        "forget" => {
            let urls: Vec<String> = call
                .get("urls")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .take(1000)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            match store::forget(&urls) {
                Ok(count) => Ok(json!({ "kind": "removed", "count": count })),
                Err(_) => error("unavailable"),
            }
        }
        "clear" => {
            let range = call.get("range").and_then(Value::as_str).unwrap_or("");
            let Ok(since) = range_start(range) else {
                return error("invalid");
            };
            match store::clear_since(since) {
                Ok(count) => Ok(json!({ "kind": "removed", "count": count })),
                Err(_) => error("unavailable"),
            }
        }
        "closed_tabs" => {
            let tabs: Vec<Value> = lock(&CLOSED)
                .iter()
                .map(|entry| {
                    json!({
                        "id": entry.index.to_string(),
                        "url": entry.url,
                        "title": entry.title,
                        "icon": null,
                    })
                })
                .collect();
            Ok(json!({ "kind": "closed_tabs", "tabs": tabs }))
        }
        "reopen_closed" => {
            let Some(index) = call
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<usize>().ok())
            else {
                return error("invalid");
            };
            if send_active(WindowRequest::ReopenClosed(index)) {
                Ok(json!({ "kind": "reopened" }))
            } else {
                error("unavailable")
            }
        }
        _ => Err("invalid history call".into()),
    }
}

// --- bookmarks -------------------------------------------------------------

fn bookmark_error(message: &str) -> Value {
    let lower = message.to_ascii_lowercase();
    let name = if lower.contains("cycle") {
        "cycle"
    } else if lower.contains("full") || lower.contains("limit") {
        "full"
    } else if lower.contains("missing") || lower.contains("not found") {
        "missing"
    } else if lower.contains("invalid") {
        "invalid"
    } else {
        "unavailable"
    };
    json!({ "kind": "error", "error": name })
}

fn view(link: &Link) -> Value {
    json!({
        "id": link.id.to_string(),
        "title": link.title,
        "url": link.url,
        "icon": null,
        "children": link.children,
        "parent": link.parent.map(|p| p.to_string()),
    })
}

/// A folder id as the pages send it: a decimal string, or null for the top.
fn folder_arg(call: &Value, name: &str) -> Result<Option<i64>, String> {
    match call.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => text.parse().map(Some).map_err(|_| "invalid".to_owned()),
        Some(_) => Err("invalid".into()),
    }
}

fn id_arg(call: &Value, name: &str) -> Result<i64, String> {
    call.get(name)
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "invalid".to_owned())
}

fn bookmark_call(args: &Value) -> Result<Value, String> {
    let call = args.get("call").ok_or("missing argument: call")?;
    let kind = call.get("kind").and_then(Value::as_str).unwrap_or("");
    let outcome = bookmark_outcome(kind, call);
    // A write changes the bar and the star in every window.
    if matches!(kind, "add_folder" | "add_link" | "rename" | "move" | "remove")
        && matches!(&outcome, Ok(v) if v.get("kind").and_then(Value::as_str) == Some("saved"))
    {
        send_all(&WindowRequest::BookmarksChanged);
    }
    Ok(outcome.unwrap_or_else(|message| bookmark_error(&message)))
}

fn bookmark_outcome(kind: &str, call: &Value) -> Result<Value, String> {
    let listing = |folder: Option<i64>| -> Result<Value, String> {
        let items = store::list(folder)?;
        let path = store::path(folder)?;
        Ok(json!({
            "kind": "listing",
            "folder": folder.map(|f| f.to_string()),
            "path": path.into_iter().map(|(id, title)| json!({"id": id.to_string(), "title": title})).collect::<Vec<_>>(),
            "items": items.iter().map(view).collect::<Vec<_>>(),
        }))
    };
    let saved = |id: Option<i64>| json!({ "kind": "saved", "id": id.map(|i| i.to_string()) });
    match kind {
        "list" => listing(folder_arg(call, "folder")?),
        "reveal" => {
            let id = id_arg(call, "id")?;
            listing(store::folder_of(id)?)
        }
        "search" => {
            let query = call.get("query").and_then(Value::as_str).unwrap_or("");
            if query.len() > 512 {
                return Err("invalid".into());
            }
            let items = store::search(query, 100)?;
            Ok(json!({ "kind": "results", "items": items.iter().map(view).collect::<Vec<_>>() }))
        }
        "add_folder" => {
            let title = call.get("title").and_then(Value::as_str).unwrap_or("");
            let id = store::add_folder(folder_arg(call, "parent")?, title)?;
            Ok(saved(Some(id)))
        }
        "add_link" => {
            let url = call.get("url").and_then(Value::as_str).unwrap_or("");
            let lower = url.to_ascii_lowercase();
            if url.len() > 4096 || !(lower.starts_with("http://") || lower.starts_with("https://")) {
                return Err("invalid".into());
            }
            let title = call.get("title").and_then(Value::as_str).unwrap_or("");
            let id = store::add_link(folder_arg(call, "parent")?, title, url)?;
            Ok(saved(Some(id)))
        }
        "rename" => {
            let title = call.get("title").and_then(Value::as_str).unwrap_or("");
            store::rename(id_arg(call, "id")?, title)?;
            Ok(saved(None))
        }
        "move" => {
            let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            store::move_to(id_arg(call, "id")?, folder_arg(call, "parent")?, index)?;
            Ok(saved(None))
        }
        "remove" => {
            store::remove(id_arg(call, "id")?)?;
            Ok(saved(None))
        }
        _ => Err("invalid".into()),
    }
}
