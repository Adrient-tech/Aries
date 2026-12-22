//! Extensions in the Aries app: the profile's extension store, the loopback
//! extension host (`aries-webext`) and the glue to the window.
//!
//! The window registers itself once with [`set_window`]; everything else
//! (the Extensions page commands in `page_commands/extensions.rs`, content
//! script injection, the Web Store install button) works through
//! [`manager`]. See `.agents/design/extensions.md` for what runs and what does not.

// Aries' lint config prefers parking_lot, which this crate does not depend on
// (the rest of the app uses the std primitives the same way).
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::Duration,
};

use aries_webext::{
    ExtensionId,
    download,
    host::{Bridge, ExtHost, Injection, TabInfo},
    manifest::RunAt,
    repo::{Record, Repo, Review},
    store,
};
use base64::Engine as _;
use serde_json::{Value, json};

/// The profile every extension belongs to (Aries has one profile for now).
pub const PROFILE_ID: &str = "default";

/// What the extension code needs from the browser window. The window
/// implements it (in `browser.rs`) and registers it with [`set_window`]. Tab
/// numbers are stable for the life of a tab; tab keys are the strings the
/// Svelte pages use for the same tab.
pub trait ExtensionWindow: Bridge {
    /// Opens a tab that is not shown in the tab strip (for background pages).
    fn open_hidden_tab(&self, url: &str) -> Option<u64>;
    /// Shows a file or folder picker; `None` when cancelled.
    fn choose_file(&self, folder: bool) -> Option<PathBuf>;
    /// The number of the tab a page-side tab key names.
    fn tab_number(&self, key: &str) -> Option<u64>;
    /// The page-side key of a tab number.
    fn tab_key(&self, number: u64) -> Option<String>;
}

struct WindowSlot(Mutex<Option<Arc<dyn ExtensionWindow>>>);

impl WindowSlot {
    fn get(&self) -> Option<Arc<dyn ExtensionWindow>> {
        self.0.lock().ok().and_then(|slot| slot.clone())
    }
}

/// Forwards the host's tab requests to whichever window is registered.
struct SlotBridge(Arc<WindowSlot>);

impl Bridge for SlotBridge {
    fn tabs(&self) -> Vec<TabInfo> {
        self.0.get().map(|w| w.tabs()).unwrap_or_default()
    }
    fn open_tab(&self, url: &str, active: bool) -> Option<u64> {
        self.0.get()?.open_tab(url, active)
    }
    fn navigate_tab(&self, id: u64, url: &str) -> bool {
        self.0.get().is_some_and(|w| w.navigate_tab(id, url))
    }
    fn close_tab(&self, id: u64) -> bool {
        self.0.get().is_some_and(|w| w.close_tab(id))
    }
    fn eval_in_tab(&self, id: u64, script: &str) -> Result<Value, String> {
        self.0
            .get()
            .ok_or_else(|| "no window".to_owned())?
            .eval_in_tab(id, script)
    }
}

pub struct Manager {
    repo: Arc<Repo>,
    host: Arc<ExtHost>,
    window: Arc<WindowSlot>,
    /// Hidden tab running each extension's background page.
    backgrounds: Mutex<HashMap<String, u64>>,
}

static MANAGER: OnceLock<Option<Manager>> = OnceLock::new();

/// The extension manager, started on first use. `None` when the store or the
/// loopback server could not start (the error is in the session log).
pub fn manager() -> Option<&'static Manager> {
    MANAGER
        .get_or_init(|| match Manager::start() {
            Ok(manager) => Some(manager),
            Err(error) => {
                crate::crash_report::log(format!("extensions unavailable: {error}"));
                None
            }
        })
        .as_ref()
}

/// Registers the window and starts the background pages of installed
/// extensions. Call once the first window can open tabs.
pub fn set_window(window: Arc<dyn ExtensionWindow>) {
    let Some(manager) = manager() else { return };
    if let Ok(mut slot) = manager.window.0.lock() {
        *slot = Some(window);
    }
    manager.ensure_backgrounds();
    manager.start_store_watch();
}

impl Manager {
    fn start() -> Result<Self, String> {
        let root = crate::settings::config_dir().join("extensions");
        let repo = Arc::new(Repo::open(&root).map_err(|e| e.to_string())?);
        let window = Arc::new(WindowSlot(Mutex::new(None)));
        let host = ExtHost::start(Arc::clone(&repo), Arc::new(SlotBridge(Arc::clone(&window))))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            repo,
            host,
            window,
            backgrounds: Mutex::new(HashMap::new()),
        })
    }

    pub fn repo(&self) -> &Arc<Repo> {
        &self.repo
    }

    pub fn host(&self) -> &Arc<ExtHost> {
        &self.host
    }

    pub fn window(&self) -> Option<Arc<dyn ExtensionWindow>> {
        self.window.get()
    }

    // ----------------------------------------------------------- page data

    /// The Extensions page's list (`WebExtensionView[]`).
    pub fn views(&self) -> Vec<Value> {
        self.repo.list().iter().map(|r| self.view(r)).collect()
    }

    fn view(&self, record: &Record) -> Value {
        let has_background = self.host.background_url(&record.id).is_some();
        let running = self
            .backgrounds
            .lock()
            .map(|b| b.contains_key(&record.id))
            .unwrap_or(false);
        let state = if !record.enabled {
            "off"
        } else if record.error.is_some() {
            "failed"
        } else if has_background && !running {
            "starting"
        } else {
            "running"
        };
        json!({
            "profile_id": PROFILE_ID,
            "install_id": record.id,
            "id": record.id,
            "name": record.name,
            "version": record.version,
            "description": record.description,
            "enabled": record.enabled,
            "icon": self.repo.icon(&record.id),
            "state": state,
            "error": record.error,
            "warnings": record.warnings,
            "limitations": record.limitations,
            "access": record.access,
            "sites": record.sites,
            "site_scoped": record.site_scoped,
            "has_options": record.has_options,
            "held_update": record.held_update,
            "sideloaded": record.sideloaded,
            "pinned": record.pinned,
        })
    }

    pub fn review_json(review: &Review) -> Value {
        serde_json::to_value(review).unwrap_or(Value::Null)
    }

    // ------------------------------------------------------------- install

    /// Downloads a Web Store extension by ID and stages it for review.
    pub fn prepare_store_id(&self, id: &ExtensionId) -> Result<Review, String> {
        let bytes = download::download_crx(id).map_err(|e| e.to_string())?;
        self.repo
            .stage_bytes(&bytes, Some(id), false)
            .map_err(|e| e.to_string())
    }

    /// Resolves what the user pasted or the tab shows (a listing address or
    /// a bare extension ID) to an extension ID.
    pub fn resolve_listing(&self, text: &str) -> Option<ExtensionId> {
        let text = text.trim();
        store::listing_id(text).or_else(|| ExtensionId::parse(text))
    }

    /// A file the user chose: a `.crx`, `.xpi`, `.zip` or an unpacked folder.
    pub fn prepare_path(&self, path: &str) -> Result<Review, String> {
        let path = PathBuf::from(path);
        if path.is_dir() {
            return self.repo.stage_dir(&path).map_err(|e| e.to_string());
        }
        let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
        if meta.len() > aries_webext::crx::MAX_CRX_SIZE as u64 {
            return Err("the file is too large".to_owned());
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        self.repo
            .stage_bytes(&bytes, None, true)
            .map_err(|e| e.to_string())
    }

    /// Installs a reviewed package and starts it.
    pub fn confirm(&self, id: &str, review_id: &str) -> Result<(), String> {
        let was_installed = self.repo.get(id).is_some();
        self.repo.confirm(id, review_id).map_err(|e| e.to_string())?;
        if was_installed {
            self.stop_background(id);
        }
        self.ensure_backgrounds();
        self.host
            .fire_installed(id, if was_installed { "update" } else { "install" });
        self.changed();
        Ok(())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        self.repo.set_enabled(id, enabled).map_err(|e| e.to_string())?;
        if enabled {
            self.ensure_backgrounds();
        } else {
            self.stop_background(id);
        }
        self.changed();
        Ok(())
    }

    pub fn uninstall(&self, id: &str) -> Result<(), String> {
        self.stop_background(id);
        self.repo.uninstall(id).map_err(|e| e.to_string())?;
        self.changed();
        Ok(())
    }

    /// Tells the pages the list and the toolbar buttons changed.
    pub fn changed(&self) {
        if let Some(pages) = crate::internal_pages::global() {
            pages.emit("aries:extensions-changed", json!({}));
        }
        self.publish_actions();
    }

    // --------------------------------------------------------- background

    /// Loads the background page of every enabled extension that has none
    /// running yet.
    pub fn ensure_backgrounds(&self) {
        let Some(window) = self.window() else { return };
        for (id, url) in self.host.background_pages() {
            let running = self
                .backgrounds
                .lock()
                .map(|b| b.contains_key(&id))
                .unwrap_or(true);
            if running {
                continue;
            }
            if let Some(tab) = window.open_hidden_tab(&url)
                && let Ok(mut map) = self.backgrounds.lock()
            {
                map.insert(id, tab);
            }
        }
    }

    fn stop_background(&self, id: &str) {
        let tab = self.backgrounds.lock().ok().and_then(|mut b| b.remove(id));
        if let (Some(tab), Some(window)) = (tab, self.window()) {
            window.close_tab(tab);
        }
    }

    // ------------------------------------------------------- toolbar icons

    /// Pushes the pinned extension buttons to the pages
    /// (`aries:extension-actions`, an `ExtensionActionsView`).
    pub fn publish_actions(&self) {
        let Some(pages) = crate::internal_pages::global() else { return };
        pages.emit("aries:extension-actions", self.actions_view());
    }

    pub fn actions_view(&self) -> Value {
        let actions: Vec<Value> = self
            .repo
            .list()
            .iter()
            .filter(|r| r.enabled && r.pinned)
            .filter_map(|record| {
                let manifest = self.repo.manifest(&record.id)?;
                let action = manifest.action()?;
                let state = self.host.action_state(&record.id);
                let label = state
                    .title
                    .clone()
                    .or(action.default_title.clone())
                    .unwrap_or_else(|| record.name.clone());
                let icon = action
                    .default_icon
                    .best(32)
                    .map(str::to_owned)
                    .or_else(|| manifest.icons().best(32).map(str::to_owned))
                    .and_then(|path| self.repo.read_file(&record.id, &path))
                    .and_then(|bytes| icon_rgba_base64(&bytes));
                Some(json!({
                    "runtime": {"install_id": record.id, "generation": "0000000000000001"},
                    "revision": format!("{:016x}", revision_of(&state.badge, &label, state.popup.as_deref())),
                    "label": label,
                    "badge": state.badge,
                    "icon_rgba_base64": icon,
                    "enabled": true,
                    "presents_popup": self.host.popup_url(&record.id).is_some(),
                    "unread_badge": false,
                }))
            })
            .collect();
        json!({
            "projection_revision": format!("{:016x}", revision_of(&actions.len().to_string(), "", None)),
            "profile_id": PROFILE_ID,
            "tab_id": Value::Null,
            "actions": actions,
        })
    }

    /// A click on an extension's toolbar button: the popup opens in a tab,
    /// or the extension's `action.onClicked` fires.
    pub fn invoke_action(&self, id: &str) -> Result<(), String> {
        let window = self.window().ok_or("no window")?;
        match self.host.popup_url(id) {
            Some(url) => {
                window.open_tab(&url, true).ok_or("could not open the popup")?;
            }
            None => {
                let active = window.tabs().into_iter().find(|t| t.active).map(|t| t.id);
                self.host.fire_action_clicked(id, active);
            }
        }
        Ok(())
    }

    // --------------------------------------------------- content scripts

    /// Scripts to evaluate in a page that finished loading: the Web Store
    /// button script on the store, and every matching content script.
    pub fn scripts_for(&self, tab: u64, url: &str) -> Vec<(RunAt, String)> {
        let mut out = Vec::new();
        if is_store_page(url) {
            out.push((RunAt::DocumentStart, store::PAGE_SCRIPT.to_owned()));
        }
        let injections: Vec<Injection> = self.host.injections_for(tab, url);
        out.extend(injections.into_iter().map(|i| (i.run_at, i.source)));
        out
    }

    // ------------------------------------------------------- store button

    /// Shows the install button state on a Web Store listing tab.
    pub fn show_store_button(&self, tab: u64, id: &str, kind: &str, label: &str) -> bool {
        let Some(window) = self.window() else { return false };
        let script = format!(
            "window.__aries_store_v1__&&(window.__aries_store_v1__.show({}),true)",
            json!({"id": id, "kind": kind, "label": label})
        );
        window.eval_in_tab(tab, &script).is_ok()
    }

    /// Watches Web Store tabs: shows the button, and reports clicks.
    fn start_store_watch(&self) {
        static STARTED: OnceLock<()> = OnceLock::new();
        if STARTED.set(()).is_err() {
            return;
        }
        let _ = thread::Builder::new().name("aries-ext-store".into()).spawn(|| {
            loop {
                thread::sleep(Duration::from_millis(700));
                if let Some(manager) = manager() {
                    manager.poll_store_tabs();
                }
            }
        });
    }

    fn poll_store_tabs(&self) {
        let Some(window) = self.window() else { return };
        for tab in window.tabs().into_iter().filter(|t| is_store_page(&t.url)) {
            let Some(id) = store::listing_id(&tab.url) else { continue };
            let answer = window.eval_in_tab(
                tab.id,
                "window.__aries_store_v1__?window.__aries_store_v1__.poll():null",
            );
            let Ok(Value::String(answer)) = answer else { continue };
            if answer == "?" {
                // The page script is ready and has no button yet.
                let installed = self.repo.get(id.as_str()).is_some();
                let (kind, label) = if installed {
                    ("remove", "Remove from Aries")
                } else {
                    ("add", "Add to Aries")
                };
                self.show_store_button(tab.id, id.as_str(), kind, label);
            } else if ExtensionId::parse(&answer).is_some() {
                let key = window.tab_key(tab.id).unwrap_or_else(|| tab.id.to_string());
                if let Some(pages) = crate::internal_pages::global() {
                    pages.emit(
                        "aries:web-extension-store-click",
                        json!({"tab_id": key, "extension_id": answer}),
                    );
                }
            }
        }
    }
}

fn is_store_page(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https" && u.host_str() == Some("chromewebstore.google.com")
    })
}

fn revision_of(a: &str, b: &str, c: Option<&str>) -> u64 {
    // FNV-1a: only used to tell one projection from the next.
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in a.bytes().chain(b.bytes()).chain(c.unwrap_or("").bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// A 32x32 RGBA copy of a PNG/JPEG/WebP/GIF icon as base64, the form the
/// toolbar projection uses. `None` for formats the app cannot decode (SVG).
fn icon_rgba_base64(bytes: &[u8]) -> Option<String> {
    let image = image::load_from_memory(bytes).ok()?;
    let rgba = image
        .resize_exact(32, 32, image::imageops::FilterType::Triangle)
        .to_rgba8();
    Some(base64::engine::general_purpose::STANDARD.encode(rgba.as_raw()))
}
