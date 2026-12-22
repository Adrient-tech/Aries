//! Aries internal pages built from the upstream UI's Svelte UI.
//!
//! the upstream UI (MPL-2.0, https://github.com/upstream-browser/the upstream UI) draws its
//! settings, notes, tasks, AI assist and onboarding screens with Svelte and
//! talks to its host through Tauri `invoke`/`listen`. Aries renders those
//! pages with its own engine, so this module provides the two things the pages
//! need:
//!
//! * **A scheme handler.** `aries://settings`, `aries://notes`,
//!   `aries://tasks`, `aries://assist` and `aries://onboarding` map to the
//!   static files built by `tools/pages/build_pages.sh` in
//!   `browser/aries/resources/pages/`. The engine has no custom-scheme
//!   hook yet, so the files are served by a tiny HTTP server bound to
//!   127.0.0.1 only. [`InternalPages::page_url`] turns an `aries://` address
//!   into the loopback URL to navigate to, and [`InternalPages::aries_url`]
//!   turns it back for the address bar.
//! * **A command dispatcher.** `resources/pages/aries-bridge.js` sends each
//!   Tauri command the pages use as `POST <prefix>__aries/invoke` and receives
//!   events by long-polling `GET <prefix>__aries/events`. [`dispatch`] answers
//!   them. Settings values are read from [`crate::settings`] and written
//!   through the [`SettingsChange`] callback the owner of the settings wires
//!   in with [`InternalPages::set_settings_writer`]. Everything else Aries has
//!   no backend for yet is listed in [`UNIMPLEMENTED`] and answers
//!   `unimplemented: <command>`; the pages show their normal error state.
//!
//! Security: the server accepts only the loopback `Host`, requires a
//! per-launch random key as the first path segment, requires the
//! `x-aries-page` header on bridge calls (a cross-origin page cannot send it
//! without a CORS preflight, which is never answered), and serves only known
//! file types from inside the resources directory.
//!
//! Modified the upstream UI files are under the MPL-2.0; see
//! `resources/pages/NOTICE-MPL.md`.

// Aries' lint config prefers parking_lot, which this crate does not depend on.
// The rest of the crate (settings.rs, crash_report.rs) uses the std primitives
// the same way.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::settings::{self, PaletteId, SearchEngine, ThemeMode};

/// Page names served as `aries://<name>`; each has `<name>.html`.
pub const PAGES: [&str; 17] = [
    "settings",
    "notes",
    "tasks",
    "assist",
    "onboarding",
    "history",
    "bookmarks",
    "library",
    "time",
    "extensions",
    "version",
    "flags",
    "crashes",
    "gpu",
    "net-internals",
    "pdf",
    "passwords",
];

/// Tauri commands the upstream UI pages call that Aries has no backend for yet.
/// Each one answers `Err("unimplemented: <command>")`. Grouped by feature; the
/// meaning of each is in `.agents/design/page-commands.md`.
pub const UNIMPLEMENTED: &[&str] = &[
    // Account and plans (the upstream UI's hosted service; Aries has no account service).
    "account_avatar_discard", "account_avatar_pick", "account_avatar_remove", "account_avatar_save",
    "account_buy", "account_cancel_code", "account_change_email", "account_delete",
    "account_deletion_code", "account_email_code", "account_export", "account_get",
    "account_manage", "account_plan_confirm", "account_plan_dismiss", "account_plan_preview",
    "account_reauth_code", "account_receipt", "account_refresh", "account_revoke_session",
    "account_send_code", "account_sessions", "account_set_daily_limit", "account_set_name",
    "account_set_server", "account_sign_out", "account_sign_out_everywhere",
    "account_usage_history", "account_verify",
    // Notes, tasks and the shared resource store behind them.
    "note_call", "resource_call", "time_call", "media_import", "media_player",
    // AI assist (Aries' agent in agent/ is not connected).
    "page_assist_ask", "page_assist_cite", "page_assist_close", "page_assist_continue",
    "page_assist_decide", "page_assist_delete", "page_assist_detach", "page_assist_focus",
    "page_assist_history", "page_assist_new", "page_assist_open", "page_assist_pick",
    "page_assist_pick_cancel", "page_assist_resume", "page_assist_status", "page_assist_stop",
    "page_style_remove", "page_style_remove_for", "page_style_toggle", "page_style_toggle_for",
    "page_styles", "page_styles_all",
    // Work (agents), AI models, connections, skills, memory, human handoff.
    "work_activity", "work_call", "work_cancel_connection_sign_in", "work_change_memory",
    "work_change_skill", "work_check_connection", "work_choose_model", "work_clear_decision_key",
    "work_clear_provider_key", "work_clear_website_data", "work_connections",
    "work_decision_preference", "work_human_check", "work_human_continue", "work_human_extend",
    "work_human_pages", "work_human_present", "work_human_release", "work_local_servers",
    "work_memories", "work_models", "work_more_models", "work_operation",
    "work_operation_status", "work_preview_connection", "work_remove_connection",
    "work_running", "work_save_connection", "work_screenshot_sites", "work_set_decision_key",
    "work_set_decision_preference", "work_set_model_effort", "work_set_model_endpoint",
    "work_set_provider_key", "work_set_screenshot_site", "work_set_site",
    "work_sign_in_connection", "work_sites", "work_skill_text", "work_skills",
    "work_test_provider_key",
    // Voice dictation.
    "voice_cancel", "voice_choose_engine", "voice_choose_language", "voice_start", "voice_status",
    "voice_stop",
    // Browser data: profiles, import/export, site data, permissions, downloads, zoom, blocker detail.
    "profiles_create", "profiles_delete", "profiles_get", "profiles_rename", "profiles_set_avatar",
    "profiles_switch", "profile_avatar_pick", "profile_rename", "import_cancel",
    "import_open_permission", "import_sources", "import_start", "export_browser_data",
    "browsing_data_call", "site_permission_set", "site_permissions", "download_call",
    "download_open_access_settings", "zoom_call", "blocker_picker", "blocker_refresh_sources",
    "blocker_retry", "blocker_site_change", "blocker_status", "favicon_probe",
    "page_permission_card_host", "page_permission_respond",
    // Shortcuts, launcher, login item, default browser, diagnostics.
    "keymap_bind", "keymap_entries", "keymap_record", "keymap_reset", "launcher_open_accessibility",
    "launcher_record_shortcut", "launcher_set_double_tap", "launcher_trigger",
    "login_item_open_settings", "login_item_set", "login_item_status", "default_browser_request",
    "default_browser_status", "diagnostics_report", "diagnostics_show_logs",
    "windows_diagnostics_settings", "windows_reputation_managed", "focus_control",
    // Updates and credentials.
    "app_relaunch", "open_software_update", "update_highlights", "update_relaunch", "update_rollback",
    "browser_credential_capability",
    "browser_passkey_authorization_request",
    // Web extensions.
    "extension_action_invoke", "web_extension_answer_access", "web_extension_cancel",
    "web_extension_choose_file", "web_extension_confirm", "web_extension_list",
    "web_extension_open_options", "web_extension_prepare", "web_extension_prepare_file",
    "web_extension_retry", "web_extension_review_update", "web_extension_set_access",
    "web_extension_set_enabled", "web_extension_set_pinned", "web_extension_store_button",
    "web_extension_uninstall",
    // Tabs and spaces (an Aries page is one tab; Aries' own tab model is native).
    "tabs_activate", "tabs_back", "tabs_close", "tabs_forward", "tabs_navigate", "tabs_open",
    "tabs_reload", "tabs_set_essential", "tabs_split", "tabs_unsplit", "tabs_leave_split",
    "tab_drop", "tab_menu_popup", "tab_set_muted", "spaces_create", "spaces_delete",
    "spaces_move_tab", "spaces_reorder", "spaces_step", "spaces_switch", "spaces_update",
    "essentials_keep", "essentials_release",
];

/// A change to a value Aries keeps in [`crate::settings::Settings`]. The page
/// dispatcher never writes settings itself; the owner of the settings (the
/// window, so it can also refresh the UI) applies the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsChange {
    Theme(ThemeMode),
    Palette(PaletteId),
    SearchEngine(SearchEngine),
    /// Home page address; an empty string means the default home page.
    HomeUrl(String),
    BlockAds(bool),
    /// One sandboxed renderer process per site (applies after a restart).
    ProcessPerSite(bool),
    /// Expose the window's tabs to MCP clients (applies after a restart).
    McpServer(bool),
}

/// Something a page asks the browser to do outside the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageRequest {
    /// Open an http(s) address, in a new tab or the page's own tab.
    OpenUrl { url: String, new_tab: bool },
    /// Run a browser command by the upstream UI command id (for example `"browser.history"`).
    Command(String),
    /// The onboarding page finished; open the start page in its place.
    OnboardingFinished,
    /// A page command needs a place to save a file. The window shows the
    /// save-file dialog and answers with [`answer_save_path`] for `id`.
    SavePath { id: u64, name: String },
}

type SettingsWriter = Arc<dyn Fn(SettingsChange) + Send + Sync>;
type RequestSink = Arc<dyn Fn(PageRequest) + Send + Sync>;

/// Events kept for pages that poll; older ones are dropped.
const EVENT_BACKLOG: usize = 256;
/// Longest a page's event poll is held open.
const POLL_HOLD: Duration = Duration::from_secs(20);
const MAX_CONNECTIONS: usize = 32;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_KEY_BYTES: usize = 64;
const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_KEYS: usize = 512;

#[derive(Default)]
struct EventLog {
    /// Id of the newest event; 0 before any.
    last: u64,
    items: VecDeque<(u64, String, Value)>,
}

#[derive(Default)]
struct Hooks {
    writer: Option<SettingsWriter>,
    sink: Option<RequestSink>,
}

struct Shared {
    /// Canonical resources directory; nothing outside it is served.
    root: PathBuf,
    /// Per-launch secret, the first path segment of every URL.
    key: String,
    port: u16,
    events: Mutex<EventLog>,
    signal: Condvar,
    hooks: Mutex<Hooks>,
    /// Values for preferences Aries does not model itself, persisted in
    /// `internal-pages.json` next to settings.json.
    store: Mutex<Option<BTreeMap<String, String>>>,
    active: AtomicUsize,
}

/// Handle to the running page server. Cloning is cheap.
#[derive(Clone)]
pub struct InternalPages {
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl InternalPages {
    /// Starts the loopback server for the files in `resources_dir`
    /// (`browser/aries/resources/pages`). Returns an error if the directory
    /// is missing or no port can be bound.
    pub fn start(resources_dir: PathBuf) -> io::Result<Self> {
        let root = fs::canonicalize(&resources_dir)?;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            root,
            key: random_key(),
            port,
            events: Mutex::new(EventLog::default()),
            signal: Condvar::new(),
            hooks: Mutex::new(Hooks::default()),
            store: Mutex::new(None),
            active: AtomicUsize::new(0),
        });
        let accept = shared.clone();
        thread::Builder::new()
            .name("aries-internal-pages".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    if accept.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        accept.active.fetch_sub(1, Ordering::SeqCst);
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    let shared = accept.clone();
                    let spawned = thread::Builder::new()
                        .name("aries-internal-page-conn".into())
                        .spawn(move || {
                            handle_connection(&shared, stream);
                            shared.active.fetch_sub(1, Ordering::SeqCst);
                        });
                    if spawned.is_err() {
                        accept.active.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })?;
        Ok(Self { shared })
    }

    /// Registers the function that applies a [`SettingsChange`]. Until it is
    /// set, setting writes that need it fail with an error the page shows.
    pub fn set_settings_writer(&self, writer: impl Fn(SettingsChange) + Send + Sync + 'static) {
        lock(&self.shared.hooks).writer = Some(Arc::new(writer));
    }

    /// Registers the function that carries out [`PageRequest`]s. Until it is
    /// set, such requests fail.
    /// Sends a request to the window, the way a page command does.
    pub fn request(&self, request: PageRequest) -> Result<(), String> {
        request_page_action(&self.shared, request)
    }

    pub fn set_request_sink(&self, sink: impl Fn(PageRequest) + Send + Sync + 'static) {
        lock(&self.shared.hooks).sink = Some(Arc::new(sink));
    }

    /// The loopback URL that serves an `aries://` page address, keeping any
    /// `#section` (for example `aries://settings/#privacy`). `None` when the
    /// address is not one of [`PAGES`].
    pub fn page_url(&self, aries_url: &str) -> Option<String> {
        let name = page_name(aries_url)?;
        let fragment = aries_url.split_once('#').map_or("", |(_, f)| f);
        let mut url = format!(
            "http://127.0.0.1:{}/{}/{name}.html",
            self.shared.port, self.shared.key
        );
        if !fragment.is_empty() {
            url.push('#');
            url.push_str(fragment);
        }
        Some(url)
    }

    /// The `aries://` address to show for a loopback page URL, or `None` when
    /// the URL is not one of this server's pages.
    pub fn aries_url(&self, url: &str) -> Option<String> {
        let prefix = format!("http://127.0.0.1:{}/{}/", self.shared.port, self.shared.key);
        let rest = url.strip_prefix(&prefix)?;
        let file = rest.split(['#', '?']).next()?;
        let name = file.strip_suffix(".html")?;
        PAGES.contains(&name).then(|| format!("aries://{name}/"))
    }

    /// Whether `url` is served by this server (used to give pages the
    /// internal-page treatment, for example hiding the raw loopback address).
    pub fn owns_url(&self, url: &str) -> bool {
        url.starts_with(&format!(
            "http://127.0.0.1:{}/{}/",
            self.shared.port, self.shared.key
        ))
    }

    /// Delivers an event to every open page. `name` is the upstream UI event name
    /// (for example `aries:ui-command`); `payload` is its JSON payload.
    pub fn emit(&self, name: &str, payload: Value) {
        emit(&self.shared, name, payload);
    }
}

fn emit(shared: &Shared, name: &str, payload: Value) {
    let mut log = lock(&shared.events);
    log.last += 1;
    let id = log.last;
    log.items.push_back((id, name.to_owned(), payload));
    while log.items.len() > EVENT_BACKLOG {
        log.items.pop_front();
    }
    drop(log);
    shared.signal.notify_all();
}

/// `aries://settings/#x` -> `settings`. Case-insensitive; accepts a missing
/// trailing slash and a query or fragment.
fn page_name(aries_url: &str) -> Option<&'static str> {
    let text = aries_url.trim();
    let scheme_end = text.find("://")?;
    if !text[..scheme_end].eq_ignore_ascii_case("aries") {
        return None;
    }
    let rest = &text[scheme_end + 3..];
    let host = rest.split(['/', '?', '#']).next()?;
    PAGES
        .iter()
        .copied()
        .find(|name| name.eq_ignore_ascii_case(host))
}

/// 128 random bits as hex. Reads the OS generator; the fallback mixes the
/// clock and process id and is only reached if /dev/urandom is unreadable.
fn random_key() -> String {
    let mut bytes = [0u8; 16];
    let read = fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes));
    if read.is_err() {
        use std::hash::{BuildHasher, Hasher, RandomState};
        for chunk in bytes.chunks_mut(8) {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos()),
            );
            hasher.write_u32(std::process::id());
            chunk.copy_from_slice(&hasher.finish().to_le_bytes()[..chunk.len()]);
        }
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn handle_connection(shared: &Shared, mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    match read_request(&mut stream) {
        Ok(request) => route(shared, &mut stream, &request),
        Err(_) => respond(&mut stream, 400, "Bad Request", &[], b"bad request"),
    }
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn read_request(stream: &mut TcpStream) -> io::Result<Request> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(at) = find(&data, b"\r\n\r\n") {
            break at;
        }
        if data.len() > MAX_HEADER_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        data.extend_from_slice(&chunk[..count]);
    };
    let head = std::str::from_utf8(&data[..header_end])
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?
        .to_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_owned();
    let target = first.next().unwrap_or("").to_owned();
    if method.is_empty() || !target.starts_with('/') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    if length > MAX_BODY_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut body = data[header_end + 4..].to_vec();
    while body.len() < length {
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        body.extend_from_slice(&chunk[..count]);
    }
    body.truncate(length);
    Ok(Request {
        method,
        target,
        headers,
        body,
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn respond(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn respond_json(stream: &mut TcpStream, value: &Value) {
    let body = value.to_string();
    respond(
        stream,
        200,
        "OK",
        &[
            ("Content-Type", "application/json; charset=utf-8"),
            ("Cache-Control", "no-store"),
        ],
        body.as_bytes(),
    );
}

fn route(shared: &Shared, stream: &mut TcpStream, request: &Request) {
    // DNS-rebinding guard: only the exact loopback origin is answered.
    let expected_host = format!("127.0.0.1:{}", shared.port);
    if request.header("host") != Some(expected_host.as_str()) {
        return respond(stream, 403, "Forbidden", &[], b"forbidden");
    }
    let path = request.target.split(['?', '#']).next().unwrap_or("");
    let query = request.target.split_once('?').map_or("", |(_, q)| q);
    let Some(rest) = path
        .strip_prefix('/')
        .and_then(|p| p.strip_prefix(shared.key.as_str()))
        .and_then(|p| p.strip_prefix('/'))
    else {
        return respond(stream, 404, "Not Found", &[], b"not found");
    };

    if let Some(call) = rest.strip_prefix("__aries/") {
        // A page of ours always sends this header; another website cannot add
        // it to a request without a CORS preflight, which is not answered.
        let cross_site = request
            .header("sec-fetch-site")
            .is_some_and(|site| site != "same-origin" && site != "none");
        if request.header("x-aries-page") != Some("1") || cross_site {
            return respond(stream, 403, "Forbidden", &[], b"forbidden");
        }
        return match (request.method.as_str(), call) {
            ("POST", "invoke") => {
                let reply = invoke(shared, &request.body);
                respond_json(stream, &reply);
            }
            ("GET", "events") => {
                let after = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("after="))
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0);
                let batch = poll_events(shared, after);
                respond_json(stream, &batch);
            }
            _ => respond(stream, 405, "Method Not Allowed", &[], b"method not allowed"),
        };
    }

    if request.method != "GET" && request.method != "HEAD" {
        return respond(stream, 405, "Method Not Allowed", &[], b"method not allowed");
    }
    serve_file(shared, stream, rest, request.method == "HEAD");
}

fn serve_file(shared: &Shared, stream: &mut TcpStream, rest: &str, head_only: bool) {
    let Some(relative) = clean_path(rest) else {
        return respond(stream, 404, "Not Found", &[], b"not found");
    };
    let Some(mime) = mime_for(&relative) else {
        return respond(stream, 404, "Not Found", &[], b"not found");
    };
    // canonicalize resolves symlinks; the result must still be inside root.
    let Ok(file) = fs::canonicalize(shared.root.join(&relative)) else {
        return respond(stream, 404, "Not Found", &[], b"not found");
    };
    if !file.starts_with(&shared.root) {
        return respond(stream, 404, "Not Found", &[], b"not found");
    }
    let Ok(bytes) = fs::read(&file) else {
        return respond(stream, 404, "Not Found", &[], b"not found");
    };
    let mut headers = vec![("Content-Type", mime), ("Cache-Control", "no-cache")];
    if mime.starts_with("text/html") {
        // Scripts only from the page's own origin; the bridge talks only to it.
        headers.push((
            "Content-Security-Policy",
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data: blob: https:; font-src 'self' data:; connect-src 'self'; \
             worker-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
        ));
    }
    let body: &[u8] = if head_only { &[] } else { &bytes };
    respond(stream, 200, "OK", &headers, body);
}

/// A request path made safe: each segment non-empty, not `.`/`..`, without
/// separators, drive letters, percent escapes or control characters.
fn clean_path(rest: &str) -> Option<PathBuf> {
    if rest.is_empty() {
        return None;
    }
    let mut path = PathBuf::new();
    for segment in rest.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains(['\\', '%', ':', '\0'])
            || segment.chars().any(char::is_control)
        {
            return None;
        }
        path.push(segment);
    }
    Some(path)
}

fn mime_for(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        _ => return None,
    })
}

/// Holds the request until an event newer than `after` exists, or the hold
/// time passes. The first poll (`after == 0`) only learns the current id:
/// events from before a page opened are not replayed.
fn poll_events(shared: &Shared, after: u64) -> Value {
    let deadline = Instant::now() + POLL_HOLD;
    let mut log = lock(&shared.events);
    if after == 0 {
        return json!({ "next": log.last, "events": [] });
    }
    while log.last <= after {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        log = shared
            .signal
            .wait_timeout(log, deadline - now)
            .map(|(guard, _)| guard)
            .unwrap_or_else(|poisoned| poisoned.into_inner().0);
    }
    let events: Vec<Value> = log
        .items
        .iter()
        .filter(|(id, _, _)| *id > after)
        .map(|(_, name, payload)| json!({ "name": name, "payload": payload }))
        .collect();
    json!({ "next": log.last, "events": events })
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn invoke(shared: &Shared, body: &[u8]) -> Value {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return json!({ "ok": false, "error": "bad request" });
    };
    let Some(command) = request.get("cmd").and_then(Value::as_str) else {
        return json!({ "ok": false, "error": "missing command" });
    };
    let empty = json!({});
    let args = request.get("args").unwrap_or(&empty);
    match dispatch(shared, command, args) {
        Ok(value) => json!({ "ok": true, "value": value }),
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

/// An accepted operation with no later status to wait for.
fn accepted() -> Value {
    json!({ "operation_id": null, "accepted": true })
}

/// Answers one Tauri command from the upstream UI pages.
///
/// Implemented: `setting_get`, `setting_set`, `search_shortcut_defaults`,
/// `operation_status`, `operation_acknowledge`, `operations_reconcile`,
/// `blocker_set_enabled`, `browser_open_url`, `run_command`,
/// `onboarding_finish`, `about_info`, `update_status`, `update_check`,
/// `onboarding_play_intro`. (`ui_ready`, `ui_info`, `tabs_bootstrap` and the
/// window-chrome no-ops are answered inside aries-bridge.js.) Anything else
/// is `unimplemented: <command>`; see [`UNIMPLEMENTED`].
fn dispatch(shared: &Shared, command: &str, args: &Value) -> Result<Value, String> {
    match command {
        "setting_get" => {
            let key = str_arg(args, "key")?;
            check_key(key)?;
            Ok(get_setting(shared, key).map_or(Value::Null, Value::String))
        }
        "setting_set" => {
            let key = str_arg(args, "key")?;
            let value = str_arg(args, "value")?;
            check_key(key)?;
            if value.len() > MAX_VALUE_BYTES {
                return Err("value too large".into());
            }
            set_setting(shared, key, value)?;
            // The preferences store listens for this to update live.
            emit(
                shared,
                "aries:ui-command",
                Value::String(format!("preference.{key}={value}")),
            );
            Ok(accepted())
        }
        // About page: Aries version and platform.
        "about_info" => Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        })),
        // Aries has no updater yet; "unavailable" is the page's own state for that.
        "update_status" | "update_check" => Ok(json!({ "state": "unavailable" })),
        // No intro animation: reported as not played.
        "onboarding_play_intro" => Ok(Value::Bool(false)),
        // the upstream UI offers its own search shortcuts; Aries starts with none.
        "search_shortcut_defaults" => Ok(json!([])),
        // Operations are applied before the call returns, so none stays pending.
        "operation_status" => Ok(json!({ "state": "unknown" })),
        "operation_acknowledge" => Ok(Value::Bool(false)),
        "operations_reconcile" => Ok(json!([])),
        "blocker_set_enabled" => {
            let enabled = args
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or("enabled must be a boolean")?;
            write_setting(shared, SettingsChange::BlockAds(enabled))?;
            Ok(accepted())
        }
        "browser_open_url" => {
            let url = str_arg(args, "url")?;
            let new_tab = args.get("newTab").and_then(Value::as_bool).unwrap_or(true);
            let lower = url.to_ascii_lowercase();
            if !(lower.starts_with("https://") || lower.starts_with("http://")) || url.len() > 4096
            {
                return Err("only http and https addresses can be opened".into());
            }
            request_page_action(
                shared,
                PageRequest::OpenUrl {
                    url: url.to_owned(),
                    new_tab,
                },
            )?;
            Ok(accepted())
        }
        "run_command" => {
            let id = str_arg(args, "id")?;
            if id.is_empty()
                || id.len() > 64
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return Err("invalid command id".into());
            }
            request_page_action(shared, PageRequest::Command(id.to_owned()))?;
            Ok(accepted())
        }
        "onboarding_finish" => {
            request_page_action(shared, PageRequest::OnboardingFinished)?;
            Ok(Value::Bool(true))
        }
        // Feature areas answer their own commands (browser/aries/src/page_commands/).
        other => crate::page_commands::dispatch(other, args)
            .unwrap_or_else(|| Err(format!("unimplemented: {other}"))),
    }
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing argument: {name}"))
}

fn check_key(key: &str) -> Result<(), String> {
    let valid = !key.is_empty()
        && key.len() <= MAX_KEY_BYTES
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err("invalid setting key".into())
    }
}

fn write_setting(shared: &Shared, change: SettingsChange) -> Result<(), String> {
    let writer = lock(&shared.hooks).writer.clone();
    match writer {
        Some(writer) => {
            writer(change);
            Ok(())
        }
        None => Err("settings are not connected".into()),
    }
}

fn request_page_action(shared: &Shared, request: PageRequest) -> Result<(), String> {
    let sink = lock(&shared.hooks).sink.clone();
    match sink {
        Some(sink) => {
            sink(request);
            Ok(())
        }
        None => Err("browser actions are not connected".into()),
    }
}

// --- settings mapping ------------------------------------------------------
//
// the upstream UI keeps every preference as a string under a dotted key. Four of them
// are values Aries already stores in settings.json and keeps there so the
// native window follows them:
//   appearance     system | light | dark            <-> Settings.theme
//   ui.theme       aries|adrient|ocean|sunset|graphite <-> Settings.palette
//   search.engine  duckduckgo | google | bing        <-> Settings.search_engine
//   tabs.home      address, empty = default          <-> Settings.home_url
// (plus blocker_set_enabled <-> Settings.block_ads). Every other key lives in
// internal-pages.json and only the pages read it.

fn palette_from(id: &str) -> Option<PaletteId> {
    PaletteId::ALL
        .into_iter()
        .find(|palette| palette.label().eq_ignore_ascii_case(id))
}

fn palette_id(palette: PaletteId) -> String {
    palette.label().to_ascii_lowercase()
}

fn engine_from(id: &str) -> Option<SearchEngine> {
    SearchEngine::ALL
        .into_iter()
        .find(|engine| engine.label().eq_ignore_ascii_case(id))
}

fn engine_id(engine: SearchEngine) -> String {
    engine.label().to_ascii_lowercase()
}

fn get_setting(shared: &Shared, key: &str) -> Option<String> {
    let current = settings::get();
    match key {
        "appearance" => Some(
            match current.theme {
                ThemeMode::System => "system",
                ThemeMode::Light => "light",
                ThemeMode::Dark => "dark",
            }
            .to_owned(),
        ),
        // A the upstream UI theme that is not an Aries palette (paper, nord, ...) is
        // kept for the pages only; Aries' own colors stay on its palette.
        "ui.theme" => stored(shared, key)
            .filter(|value| palette_from(value).is_none())
            .or_else(|| Some(palette_id(current.palette))),
        "search.engine" => Some(engine_id(current.search_engine)),
        "privacy.process_per_site" => Some(current.process_per_site.to_string()),
        "ai.mcp_server" => Some(current.mcp_server.to_string()),
        "tabs.home" => Some(
            if current.home_url == crate::start_page::HOME_URL {
                String::new()
            } else {
                current.home_url
            },
        ),
        _ => stored(shared, key),
    }
}

fn set_setting(shared: &Shared, key: &str, value: &str) -> Result<(), String> {
    match key {
        "appearance" => {
            let mode = match value {
                "system" => ThemeMode::System,
                "light" => ThemeMode::Light,
                "dark" => ThemeMode::Dark,
                _ => return Err("unknown appearance".into()),
            };
            write_setting(shared, SettingsChange::Theme(mode))
        }
        "ui.theme" => match palette_from(value) {
            Some(palette) => {
                write_setting(shared, SettingsChange::Palette(palette))?;
                // Drop an older page-only theme so reads follow the palette.
                remove_stored(shared, key);
                Ok(())
            }
            None => store(shared, key, value),
        },
        "privacy.process_per_site" => match value {
            "true" => write_setting(shared, SettingsChange::ProcessPerSite(true)),
            "false" => write_setting(shared, SettingsChange::ProcessPerSite(false)),
            _ => Err("expected true or false".into()),
        },
        "ai.mcp_server" => match value {
            "true" => write_setting(shared, SettingsChange::McpServer(true)),
            "false" => write_setting(shared, SettingsChange::McpServer(false)),
            _ => Err("expected true or false".into()),
        },
        "search.engine" => match engine_from(value) {
            Some(engine) => write_setting(shared, SettingsChange::SearchEngine(engine)),
            None => Err("Aries supports DuckDuckGo, Google and Bing".into()),
        },
        "tabs.home" => {
            let lower = value.to_ascii_lowercase();
            if !value.is_empty() && !lower.starts_with("https://") && !lower.starts_with("http://")
            {
                return Err("home page must be an http or https address".into());
            }
            write_setting(shared, SettingsChange::HomeUrl(value.to_owned()))
        }
        _ => store(shared, key, value),
    }
}

// --- page-only preference store -------------------------------------------

fn store_path() -> PathBuf {
    settings::config_dir().join("internal-pages.json")
}

fn with_store<R>(shared: &Shared, f: impl FnOnce(&mut BTreeMap<String, String>) -> R) -> R {
    let mut guard = lock(&shared.store);
    let map = guard.get_or_insert_with(|| {
        fs::read_to_string(store_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    });
    f(map)
}

fn stored(shared: &Shared, key: &str) -> Option<String> {
    with_store(shared, |map| map.get(key).cloned())
}

fn store(shared: &Shared, key: &str, value: &str) -> Result<(), String> {
    with_store(shared, |map| {
        if !map.contains_key(key) && map.len() >= MAX_KEYS {
            return Err("too many settings".to_owned());
        }
        map.insert(key.to_owned(), value.to_owned());
        persist(map);
        Ok(())
    })
}

fn remove_stored(shared: &Shared, key: &str) {
    with_store(shared, |map| {
        if map.remove(key).is_some() {
            persist(map);
        }
    });
}

/// Writes through a temp file and rename, like settings.json.
fn persist(map: &BTreeMap<String, String>) {
    let path = store_path();
    let _ = fs::create_dir_all(settings::config_dir());
    if let Ok(text) = serde_json::to_string_pretty(map) {
        let temp = path.with_extension("json.tmp");
        if fs::write(&temp, text).is_ok() {
            let _ = fs::rename(temp, path);
        }
    }
}

// --- Process-wide wiring ------------------------------------------------------

/// What the page server asks of the browser window.
#[derive(Clone)]
pub enum PageUiEvent {
    Request(PageRequest),
    /// A setting changed; the window should redraw.
    SettingsChanged,
}

static GLOBAL: std::sync::OnceLock<InternalPages> = std::sync::OnceLock::new();
/// Settings changes reach every window; requests (open an address, a command,
/// a save dialog) go to the window in front.
static UI_EVENTS: crate::routing::WindowRouter<PageUiEvent> = crate::routing::WindowRouter::new();

/// Starts the page server for `<resources>/aries` once, with settings and
/// requests wired to the browser. Missing pages (not built yet) only log.
pub fn install_global(resources: Option<PathBuf>) {
    let Some(dir) = resources.map(|dir| dir.join("pages")) else {
        eprintln!("Aries internal pages: resources folder not found");
        return;
    };
    let pages = match InternalPages::start(dir) {
        Ok(pages) => pages,
        Err(error) => {
            eprintln!("Aries internal pages are unavailable: {error}");
            return;
        }
    };
    pages.set_settings_writer(move |change| {
        match change {
            SettingsChange::Theme(mode) => settings::update(|s| s.theme = mode),
            SettingsChange::Palette(palette) => settings::update(|s| s.palette = palette),
            SettingsChange::SearchEngine(engine) => settings::update(|s| s.search_engine = engine),
            SettingsChange::HomeUrl(url) => settings::update(|s| {
                s.home_url = if url.trim().is_empty() {
                    crate::start_page::HOME_URL.to_owned()
                } else {
                    url
                };
            }),
            SettingsChange::BlockAds(enabled) => {
                settings::update(|s| s.block_ads = enabled);
                crate::content_blocking::set_enabled(enabled);
            }
            SettingsChange::ProcessPerSite(enabled) => {
                settings::update(|s| s.process_per_site = enabled);
            }
            SettingsChange::McpServer(enabled) => {
                settings::update(|s| s.mcp_server = enabled);
            }
        }
        UI_EVENTS.broadcast(&PageUiEvent::SettingsChanged);
    });
    // "Relaunch" and "Update" from a page end in an orderly quit: the window
    // saves its tabs and settings before the process leaves.
    crate::page_commands::system::set_quit_hook(move || {
        let _ = UI_EVENTS.send_active(PageUiEvent::Request(PageRequest::Command("app.quit".to_owned())));
    });
    pages.set_request_sink(move |request| {
        let _ = UI_EVENTS.send_active(PageUiEvent::Request(request));
    });
    let _ = GLOBAL.set(pages);
}

type SaveWaiters = Mutex<std::collections::HashMap<u64, std::sync::mpsc::Sender<Option<PathBuf>>>>;

fn save_waiters() -> &'static SaveWaiters {
    static WAITERS: std::sync::OnceLock<SaveWaiters> = std::sync::OnceLock::new();
    WAITERS.get_or_init(Default::default)
}

/// Shows the window's save-file dialog and waits for the answer. Called from
/// a page-server thread, never from the window thread. `Ok(None)` means the
/// person cancelled. At most ten minutes are waited.
pub fn choose_save_path(name: &str) -> Result<Option<PathBuf>, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let pages = GLOBAL.get().ok_or("browser actions are not connected")?;
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (sender, receiver) = std::sync::mpsc::channel();
    lock(save_waiters()).insert(id, sender);
    if let Err(error) = pages.request(PageRequest::SavePath { id, name: name.to_owned() }) {
        lock(save_waiters()).remove(&id);
        return Err(error);
    }
    let answer = receiver.recv_timeout(Duration::from_secs(600));
    lock(save_waiters()).remove(&id);
    answer.map_err(|_| "no answer from the save dialog".to_owned())
}

/// The window's answer to a [`PageRequest::SavePath`].
pub fn answer_save_path(id: u64, path: Option<PathBuf>) {
    if let Some(sender) = lock(save_waiters()).remove(&id) {
        let _ = sender.send(path);
    }
}

pub fn global() -> Option<&'static InternalPages> {
    GLOBAL.get()
}

/// The receiver of page events for this window; each window registers once.
pub fn ui_events_for(window: u64) -> tokio::sync::mpsc::UnboundedReceiver<PageUiEvent> {
    UI_EVENTS.register(window)
}

/// The window in front gets the page requests.
pub fn set_active_window(window: u64) {
    UI_EVENTS.set_active(window);
}

/// Releases a window's receiver when it closes.
pub fn release_window(window: u64) {
    UI_EVENTS.unregister(window);
}

/// Loads `aries://settings/` and the other built-in pages from the page
/// server; any other address is returned unchanged.
pub fn resolve(url: &str) -> String {
    global()
        .and_then(|pages| pages.page_url(url))
        .unwrap_or_else(|| url.to_owned())
}

/// The address to show for `url`: `aries://settings/` instead of the raw
/// loopback page address.
pub fn display(url: &str) -> Option<String> {
    global().and_then(|pages| pages.aries_url(url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_names() {
        assert_eq!(page_name("aries://settings/"), Some("settings"));
        assert_eq!(page_name("ARIES://Notes"), Some("notes"));
        assert_eq!(page_name("aries://tasks/#x"), Some("tasks"));
        assert_eq!(page_name("aries://downloads/"), None);
        assert_eq!(page_name("https://settings/"), None);
    }

    #[test]
    fn paths_are_confined() {
        assert!(clean_path("assets/app.js").is_some());
        assert!(clean_path("../secret").is_none());
        assert!(clean_path("a//b").is_none());
        assert!(clean_path("a/%2e%2e/b").is_none());
        assert!(clean_path("C:/x").is_none());
        assert!(clean_path("").is_none());
    }

    #[test]
    fn only_known_types_are_served() {
        assert!(mime_for(Path::new("settings.html")).is_some());
        assert!(mime_for(Path::new("COMMANDS.md")).is_none());
        assert!(mime_for(Path::new("noext")).is_none());
    }

    #[test]
    fn keys_are_validated() {
        assert!(check_key("ui.theme").is_ok());
        assert!(check_key("a b").is_err());
        assert!(check_key("").is_err());
    }
}
