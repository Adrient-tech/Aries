//! The extension host: a loopback HTTP server that
//!
//! * serves the files of installed extensions (`/<key>/x/<id>/<path>`), with
//!   the `chrome.*` shim added to HTML pages;
//! * serves a generated background page for each extension
//!   (`/<key>/bg/<id>`), which the browser loads in a hidden tab;
//! * answers the shim's API calls (`POST /<key>/api`, see `api.rs`);
//! * delivers events to extension contexts by long polling (`GET /<key>/poll`).
//!
//! Security: bound to 127.0.0.1 only; the first path segment is a random
//! per-launch key; the `Host` header must name the loopback address (against
//! DNS rebinding). Known gap: until the engine has a `chrome-extension://`
//! origin and isolated worlds, all extensions share one web origin and a
//! content script's key is readable by a hostile page. Content contexts can
//! therefore only call the small `CONTENT_METHODS` set (`api.rs`).

mod api;
mod server;
mod storage;
mod util;

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use serde_json::{Map, Value, json};
use url::Url;

use crate::manifest::{Background, Manifest, RunAt, World};
use crate::matching::{self, plan_for};
use crate::repo::{Record, Repo};
use util::{html_escape, random_key, script_safe, tab_value};

const SHIM: &str = include_str!("../shim.js");
const MAX_BODY: usize = 8 * 1024 * 1024;
const POLL_WAIT: Duration = Duration::from_secs(25);
const CONTEXT_IDLE: Duration = Duration::from_secs(120);
const REPLY_WAIT: Duration = Duration::from_secs(30);

/// A browser tab as the extension APIs see it.
#[derive(Debug, Clone)]
pub struct TabInfo {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub active: bool,
}

/// What the host needs from the window. Implemented by the browser app; all
/// methods may be called from server threads.
pub trait Bridge: Send + Sync {
    fn tabs(&self) -> Vec<TabInfo>;
    fn open_tab(&self, url: &str, active: bool) -> Option<u64>;
    fn navigate_tab(&self, id: u64, url: &str) -> bool;
    fn close_tab(&self, id: u64) -> bool;
    /// Runs a script in the tab's page and returns its JSON value.
    fn eval_in_tab(&self, id: u64, script: &str) -> Result<Value, String>;
}

/// A content script ready to evaluate in a page.
#[derive(Debug, Clone)]
pub struct Injection {
    pub extension_id: String,
    pub run_at: RunAt,
    pub source: String,
}

/// Toolbar state an extension set through `chrome.action`.
#[derive(Debug, Clone, Default)]
pub struct ActionState {
    pub badge: String,
    pub badge_color: Option<String>,
    pub title: Option<String>,
    pub popup: Option<String>,
}

/// One running piece of an extension (background page, extension page or
/// content script) that polls for events.
struct Ctx {
    ext: String,
    kind: String,
    tab: Option<u64>,
    queue: VecDeque<Value>,
    seen: Instant,
}

struct Waiter {
    remaining: usize,
    value: Option<Value>,
}

#[derive(Default)]
struct State {
    ctxs: HashMap<String, Ctx>,
    next_ctx: u64,
    next_msg: u64,
    waiters: HashMap<u64, Waiter>,
    session: HashMap<String, Map<String, Value>>,
    actions: HashMap<String, ActionState>,
}

pub struct ExtHost {
    repo: Arc<Repo>,
    bridge: Arc<dyn Bridge>,
    key: String,
    port: u16,
    state: Mutex<State>,
    cv: Condvar,
}

impl ExtHost {
    /// Starts the server on a free loopback port.
    pub fn start(repo: Arc<Repo>, bridge: Arc<dyn Bridge>) -> io::Result<Arc<Self>> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let host = Arc::new(Self {
            repo,
            bridge,
            key: random_key(),
            port,
            state: Mutex::new(State::default()),
            cv: Condvar::new(),
        });
        let accepting = Arc::clone(&host);
        thread::Builder::new()
            .name("aries-ext-host".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let host = Arc::clone(&accepting);
                    let _ = thread::Builder::new()
                        .name("aries-ext-conn".into())
                        .spawn(move || host.serve(stream));
                }
            })?;
        Ok(host)
    }

    pub fn repo(&self) -> &Arc<Repo> {
        &self.repo
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}/{}", self.port, self.key)
    }

    /// Address of a file inside an extension.
    pub fn extension_url(&self, id: &str, path: &str) -> String {
        format!("{}/x/{id}/{}", self.base(), path.trim_start_matches('/'))
    }

    /// Address of the generated background page of an extension.
    pub fn background_url(&self, id: &str) -> Option<String> {
        let manifest = self.repo.manifest(id)?;
        manifest.background()?;
        Some(format!("{}/bg/{id}", self.base()))
    }

    /// Where the options page of an extension lives.
    pub fn options_url(&self, id: &str) -> Option<String> {
        let page = self.repo.manifest(id)?.options_page()?;
        Some(self.extension_url(id, &page))
    }

    /// The popup address for a toolbar click, honouring `action.setPopup`.
    pub fn popup_url(&self, id: &str) -> Option<String> {
        let override_popup = self.state.lock().actions.get(id).and_then(|a| a.popup.clone());
        let page = match override_popup {
            Some(page) if !page.is_empty() => page,
            Some(_) => return None,
            None => self.repo.manifest(id)?.action()?.default_popup?,
        };
        Some(self.extension_url(id, &page))
    }

    pub fn action_state(&self, id: &str) -> ActionState {
        self.state.lock().actions.get(id).cloned().unwrap_or_default()
    }

    /// `(id, background page address)` of every enabled extension that has a
    /// background context. The browser loads each in a hidden tab.
    pub fn background_pages(&self) -> Vec<(String, String)> {
        self.repo
            .list()
            .into_iter()
            .filter(|record| record.enabled)
            .filter_map(|record| {
                let url = self.background_url(&record.id)?;
                Some((record.id, url))
            })
            .collect()
    }

    /// Tells an extension's background context the toolbar button was clicked.
    pub fn fire_action_clicked(&self, id: &str, tab: Option<u64>) {
        let tab_json = tab
            .and_then(|tab| self.bridge.tabs().into_iter().find(|t| t.id == tab))
            .map(|t| tab_value(&t))
            .unwrap_or(Value::Null);
        self.broadcast(id, &["bg", "page"], json!({"t": "action", "tab": tab_json}));
    }

    /// Tells a freshly loaded background context why it started.
    pub fn fire_installed(&self, id: &str, reason: &str) {
        self.broadcast(id, &["bg"], json!({"t": "installed", "reason": reason}));
    }

    fn broadcast(&self, ext: &str, kinds: &[&str], event: Value) {
        let mut state = self.state.lock();
        for ctx in state.ctxs.values_mut() {
            if ctx.ext == ext && kinds.contains(&ctx.kind.as_str()) {
                ctx.queue.push_back(event.clone());
            }
        }
        drop(state);
        self.cv.notify_all();
    }

    /// Whether `record` may run on `url`, by the user's access choice.
    fn may_run_on(record: &Record, url: &Url) -> bool {
        if !record.enabled {
            return false;
        }
        match record.access.as_str() {
            "click" if record.site_scoped => false,
            "sites" if record.site_scoped => matching::any_matches(&record.sites, url),
            _ => true,
        }
    }

    /// Content scripts (and CSS) to evaluate in a page that just loaded in
    /// tab `tab`. Scripts run after load, wrapped in a function that is
    /// handed `chrome` and `browser`.
    pub fn injections_for(&self, tab: u64, page_url: &str) -> Vec<Injection> {
        let Ok(url) = Url::parse(page_url) else {
            return Vec::new();
        };
        if !matches!(url.scheme(), "http" | "https" | "file") {
            return Vec::new();
        }
        let mut out = Vec::new();
        for record in self.repo.list() {
            if !Self::may_run_on(&record, &url) {
                continue;
            }
            let Some(manifest) = self.repo.manifest(&record.id) else {
                continue;
            };
            for plan in plan_for(&manifest.content_scripts(), page_url) {
                let mut css_code = String::new();
                for css in &plan.css {
                    if let Some(bytes) = self.repo.read_file(&record.id, css) {
                        let text = String::from_utf8_lossy(&bytes).into_owned();
                        css_code.push_str(&format!(
                            "{{const s=document.createElement('style');s.textContent={};\
                             (document.head||document.documentElement).appendChild(s);}}\n",
                            Value::String(text)
                        ));
                    }
                }
                let mut code = String::new();
                for js in &plan.js {
                    if let Some(bytes) = self.repo.read_file(&record.id, js) {
                        code.push_str(&String::from_utf8_lossy(&bytes));
                        code.push_str("\n;\n");
                    }
                }
                let source = if code.is_empty() {
                    css_code
                } else if plan.world == World::Main {
                    format!("{css_code}(function(){{\n{code}\n}})();")
                } else {
                    let shim = self.shim_source(&record.id, &manifest, "content", Some(tab));
                    format!(
                        "{css_code}(function(){{ const chrome={shim}; const browser=chrome;\n{code}\n}})();"
                    )
                };
                if !source.is_empty() {
                    out.push(Injection {
                        extension_id: record.id.clone(),
                        run_at: plan.run_at,
                        source,
                    });
                }
            }
        }
        out
    }

    /// Filter lines for the content blocker from every enabled extension's
    /// enabled static rulesets and its dynamic rules.
    pub fn net_filters(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for record in self.repo.list().into_iter().filter(|r| r.enabled) {
            let Some(manifest) = self.repo.manifest(&record.id) else {
                continue;
            };
            let resources = &manifest.raw()["declarative_net_request"]["rule_resources"];
            let enabled = self.enabled_rulesets(&record.id, &manifest);
            for resource in resources.as_array().into_iter().flatten() {
                let id = resource["id"].as_str().unwrap_or_default();
                if !enabled.iter().any(|e| e == id) {
                    continue;
                }
                let Some(path) = resource["path"].as_str() else { continue };
                if let Some(bytes) = self.repo.read_file(&record.id, path)
                    && let Ok(rules) = serde_json::from_slice::<Value>(&bytes)
                {
                    lines.extend(crate::dnr::convert(&rules).0);
                }
            }
            lines.extend(crate::dnr::convert(&self.read_json(&record.id, "dnr-dynamic.json")).0);
        }
        lines
    }

    fn read_json(&self, id: &str, name: &str) -> Value {
        fs::read_to_string(self.repo.data_dir(id).join(name))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null)
    }

    fn write_json(&self, id: &str, name: &str, value: &Value) -> Result<(), String> {
        let dir = self.repo.data_dir(id);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let tmp = dir.join(format!("{name}.tmp"));
        fs::write(&tmp, value.to_string()).map_err(|e| e.to_string())?;
        fs::rename(tmp, dir.join(name)).map_err(|e| e.to_string())
    }

    /// The `chrome` object for one context, as a JavaScript expression.
    fn shim_source(&self, id: &str, manifest: &Manifest, kind: &str, tab: Option<u64>) -> String {
        let messages = self.messages_json(id, manifest);
        let shim = SHIM
            .replace("__BASE__", &self.base())
            .replace("__EXT__", id)
            .replace("__KIND__", kind)
            .replace("__TAB__", &tab.map_or_else(|| "null".to_owned(), |t| t.to_string()))
            .replace("__MANIFEST__", &script_safe(&manifest.raw().to_string()))
            .replace("__MESSAGES__", &script_safe(&messages.to_string()));
        // The file is one `(function(){...})();` statement; drop the `;` so it is an expression.
        shim.trim_end().trim_end_matches(';').to_owned()
    }

    fn messages_json(&self, id: &str, manifest: &Manifest) -> Value {
        let mut locales = vec!["en".to_owned(), "en_US".to_owned(), "en_GB".to_owned()];
        if let Some(default) = manifest.default_locale() {
            locales.push(default.to_owned());
        }
        for locale in locales.iter().rev() {
            // `read_file` normalizes the path, so a hostile locale name stays inside the package.
            let path = format!("_locales/{locale}/messages.json");
            let Some(bytes) = self.repo.read_file(id, &path) else { continue };
            let Ok(value) = crate::manifest::parse_lenient(&String::from_utf8_lossy(&bytes)) else {
                continue;
            };
            let Some(entries) = value.as_object() else { continue };
            let mut fixed = Map::new();
            for (name, entry) in entries {
                let mut entry = entry.clone();
                // Placeholder names are matched case-insensitively.
                if let Some(placeholders) = entry.get("placeholders").and_then(Value::as_object) {
                    let lowered: Map<String, Value> = placeholders
                        .iter()
                        .map(|(k, v)| (k.to_lowercase(), v.clone()))
                        .collect();
                    entry["placeholders"] = Value::Object(lowered);
                }
                fixed.insert(name.clone(), entry);
            }
            return Value::Object(fixed);
        }
        json!({})
    }

    fn background_page(&self, id: &str) -> Option<String> {
        let manifest = self.repo.manifest(id)?;
        let background = manifest.background()?;
        if let Background::Page(page) = &background {
            // The page itself is served with the shim added.
            return Some(format!(
                "<!doctype html><meta http-equiv=refresh content=\"0;url={}\">",
                html_escape(&self.extension_url(id, page))
            ));
        }
        let shim = self.shim_source(id, &manifest, "bg", None);
        let mut html = format!(
            "<!doctype html><meta charset=utf-8><title>{} background</title>\
             <script>window.chrome={shim};window.browser=window.chrome;</script>",
            html_escape(&manifest.name().unwrap_or_default()),
        );
        match background {
            Background::Scripts(scripts) => {
                for script in scripts {
                    html.push_str(&format!(
                        "<script src=\"{}\"></script>",
                        html_escape(&self.extension_url(id, &script))
                    ));
                }
            }
            Background::ServiceWorker { path, module } => {
                html.push_str(&format!(
                    "<script{} src=\"{}\"></script>",
                    if module { " type=module" } else { "" },
                    html_escape(&self.extension_url(id, &path))
                ));
            }
            Background::Page(_) => {}
        }
        Some(html)
    }
}
