//! Ad and tracker blocking: filter list files, refresh, per-site pause,
//! hand-picked hidden elements, daily counts and the status the Settings page
//! shows (`blocker_*` page commands, see `page_commands/site.rs`).
//!
//! Lists (EasyList and EasyPrivacy) are kept on disk and loaded into the
//! engine's content blocker (`aries-content-blocker`). They refresh once a
//! week in the background or on request. The refresh follows the ideas of
//! the upstream UI's `blocker-update` (MPL-2.0), without its signed-package
//! chain: a download is size-limited, checked to look like a filter list, may
//! not shrink the installed list by more than half (rollback guard), and is
//! written atomically. A failed refresh keeps the lists already installed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const LISTS: [(&str, &str); 2] = [
    ("easylist", "https://easylist.to/easylist/easylist.txt"),
    ("easyprivacy", "https://easylist.to/easylist/easyprivacy.txt"),
];
const REFRESH: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A list smaller than this is not a filter list.
const MIN_LIST_BYTES: usize = 1024;
/// Longest CSS selector a hand-picked element may use.
const MAX_SELECTOR: usize = 300;
/// Most hand-picked hides kept for one site.
const MAX_HIDES_PER_SITE: usize = 64;
const PROFILE: &str = "default";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn dir() -> PathBuf {
    crate::settings::cache_dir().join("content-blocking")
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn age(path: &Path) -> Option<Duration> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    SystemTime::now().duration_since(modified).ok()
}

fn modified_unix(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    modified.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

// ---------------------------------------------------------------------------
// Source (filter list) state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourcePhase {
    Idle,
    Fresh,
    Stale,
    Refreshing,
    Failed,
}

impl SourcePhase {
    fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Refreshing => "refreshing",
            Self::Failed => "failed",
        }
    }
}

struct State {
    phase: SourcePhase,
    /// Category in the words of the upstream UI's `BlockerSourceFailure`.
    failure: Option<&'static str>,
    last_attempt: Option<u64>,
    installed: Option<u64>,
    count: usize,
    bytes: u64,
    /// Bumped each time the engine gets a new set of lists.
    generation: u64,
    failed_generation: Option<u64>,
    /// The page in front: tab id and page host.
    focus: Option<(u64, String)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    phase: SourcePhase::Idle,
    failure: None,
    last_attempt: None,
    installed: None,
    count: 0,
    bytes: 0,
    generation: 0,
    failed_generation: None,
    focus: None,
});
static REFRESHING: AtomicBool = AtomicBool::new(false);

/// Applies the setting now and loads the lists on a background thread.
pub fn start(enabled: bool) {
    aries_core::content_blocker::set_enabled(enabled);
    apply_site_store();
    let _ = std::thread::Builder::new()
        .name("aries-content-blocking".into())
        .spawn(|| {
            refresh(false);
            // Fold the engine's counters into the daily totals now and then.
            loop {
                std::thread::sleep(Duration::from_secs(60));
                sample_stats();
            }
        });
}

pub fn set_enabled(enabled: bool) {
    aries_core::content_blocker::set_enabled(enabled);
    announce();
}

/// Loads (and when needed downloads) the lists. `force` downloads now even
/// when the files are fresh. Only one refresh runs at a time.
fn refresh(force: bool) {
    if REFRESHING.swap(true, Ordering::AcqRel) {
        return;
    }
    {
        let mut state = lock(&STATE);
        state.phase = SourcePhase::Refreshing;
        state.last_attempt = Some(now_unix());
    }
    announce();
    let result = load(force);
    {
        let mut state = lock(&STATE);
        match result {
            Ok(()) => {
                state.failure = None;
                state.failed_generation = None;
                let compiled = dir().join("engine.dat");
                state.installed = modified_unix(&compiled);
                state.phase = if age(&compiled).is_some_and(|age| age < REFRESH) {
                    SourcePhase::Fresh
                } else {
                    SourcePhase::Stale
                };
            }
            Err(failure) => {
                eprintln!("Aries: ad blocking lists not refreshed ({failure})");
                state.failure = Some(failure.category());
                state.failed_generation = Some(state.generation);
                state.phase = if aries_core::content_blocker::is_ready() {
                    SourcePhase::Stale
                } else {
                    SourcePhase::Failed
                };
            }
        }
    }
    REFRESHING.store(false, Ordering::Release);
    announce();
}

#[derive(Debug)]
enum LoadFailure {
    Transport,
    Manifest,
    Storage,
    Rollback,
}

impl LoadFailure {
    fn category(&self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::Manifest => "manifest",
            Self::Storage => "storage",
            Self::Rollback => "rollback",
        }
    }
}

impl std::fmt::Display for LoadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Transport => "no filter list could be downloaded",
            Self::Manifest => "a downloaded file is not a filter list",
            Self::Storage => "the filter lists could not be saved",
            Self::Rollback => "a downloaded list is much smaller than the installed one",
        })
    }
}

/// True when the text looks like an Adblock-style filter list.
fn looks_like_filter_list(text: &str) -> bool {
    text.len() >= MIN_LIST_BYTES
        && (text.starts_with("[Adblock") || text.starts_with("[uBlock") || text.contains("\n! "))
        && text.lines().filter(|line| line.starts_with("||")).take(20).count() >= 10
}

/// Writes through a temporary file so a crash never leaves half a list.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path)
}

fn load(force: bool) -> std::result::Result<(), LoadFailure> {
    let dir = dir();
    std::fs::create_dir_all(&dir).map_err(|_| LoadFailure::Storage)?;
    let compiled = dir.join("engine.dat");
    let fresh = age(&compiled).is_some_and(|age| age < REFRESH);
    if !force
        && fresh
        && let Ok(bytes) = std::fs::read(&compiled)
        && aries_core::content_blocker::install_serialized(&bytes)
    {
        let mut state = lock(&STATE);
        state.generation += 1;
        state.bytes = bytes.len() as u64;
        state.count = LISTS.len();
        return Ok(());
    }
    let mut texts = Vec::new();
    let mut failure = None;
    for (name, url) in LISTS {
        let path = dir.join(format!("{name}.txt"));
        let stale = force || age(&path).is_none_or(|age| age >= REFRESH);
        if stale {
            match crate::wallpaper::download(url) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if !looks_like_filter_list(&text) {
                        failure = Some(LoadFailure::Manifest);
                    } else if std::fs::metadata(&path)
                        .is_ok_and(|old| (text.len() as u64) < old.len() / 2)
                    {
                        failure = Some(LoadFailure::Rollback);
                    } else if write_atomic(&path, text.as_bytes()).is_err() {
                        failure = Some(LoadFailure::Storage);
                    }
                }
                Err(_) => failure = failure.or(Some(LoadFailure::Transport)),
            }
        }
        if let Ok(text) = std::fs::read_to_string(&path) {
            texts.push(text);
        }
    }
    if texts.is_empty() {
        return Err(failure.unwrap_or(LoadFailure::Transport));
    }
    let count = aries_core::content_blocker::install(texts.iter().map(String::as_str));
    let mut bytes_total = texts.iter().map(|t| t.len() as u64).sum();
    if let Some(bytes) = aries_core::content_blocker::serialize() {
        bytes_total = bytes.len() as u64;
        write_atomic(&compiled, &bytes).map_err(|_| LoadFailure::Storage)?;
    }
    {
        let mut state = lock(&STATE);
        state.generation += 1;
        state.count = count;
        state.bytes = bytes_total;
    }
    match failure {
        // Some lists refreshed, one did not: the installed set still works,
        // but the problem is reported.
        Some(failure) => Err(failure),
        None => Ok(()),
    }
}

/// `blocker_refresh_sources`: refresh now on a background thread.
pub fn refresh_sources() -> bool {
    if REFRESHING.load(Ordering::Acquire) {
        return false;
    }
    std::thread::Builder::new()
        .name("aries-content-blocking-refresh".into())
        .spawn(|| refresh(true))
        .is_ok()
}

/// `blocker_retry`: try again, but only for the failure the page shows.
pub fn retry(failed_generation: &str) -> bool {
    let matches = {
        let state = lock(&STATE);
        state.failure.is_some()
            && state
                .failed_generation
                .is_some_and(|generation| generation.to_string() == failed_generation)
    };
    matches && refresh_sources()
}

// ---------------------------------------------------------------------------
// Per-site settings: paused sites and hand-picked hides
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
struct Hide {
    id: String,
    site: String,
    label: String,
    selector: String,
    enabled: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct SiteStore {
    #[serde(default)]
    paused: Vec<String>,
    #[serde(default)]
    hides: Vec<Hide>,
}

fn site_store_path() -> PathBuf {
    crate::settings::config_dir().join("blocker-sites.json")
}

fn site_store() -> &'static Mutex<SiteStore> {
    static STORE: OnceLock<Mutex<SiteStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        let store = std::fs::read_to_string(site_store_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Mutex::new(store)
    })
}

fn save_site_store(store: &SiteStore) {
    let path = site_store_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_vec(store) {
        let _ = write_atomic(&path, &text);
    }
}

/// Pushes the saved per-site settings into the engine.
fn apply_site_store() {
    let store = lock(site_store());
    aries_core::content_blocker::set_paused_sites(store.paused.iter().cloned());
    apply_hides(&store);
}

fn apply_hides(store: &SiteStore) {
    let mut by_site: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for hide in store.hides.iter().filter(|hide| hide.enabled) {
        by_site
            .entry(hide.site.as_str())
            .or_default()
            .push(hide.selector.clone());
    }
    // Sites that lost their last enabled hide must be cleared too.
    for hide in &store.hides {
        if !by_site.contains_key(hide.site.as_str()) {
            aries_core::content_blocker::set_personal_hides(&hide.site, Vec::new());
        }
    }
    for (site, selectors) in by_site {
        aries_core::content_blocker::set_personal_hides(site, selectors);
    }
}

/// Page host of an http(s) address, without `www.`; `None` for other pages.
pub fn site_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(host.trim_start_matches("www.").to_owned())
}

/// Tells the blocker which page is in front (call when the active tab or its
/// address changes). The Settings page shows that page's pause switch.
pub fn set_focused_page(tab: u64, url: &str) {
    let site = site_of(url);
    {
        let mut state = lock(&STATE);
        let next = site.map(|site| (tab, site));
        if state.focus == next {
            return;
        }
        state.focus = next;
    }
    announce();
}

/// Requests blocked on `url`'s site since start (for the site panel).
pub fn blocked_on(url: &str) -> u64 {
    site_of(url).map_or(0, |site| {
        aries_core::content_blocker::blocked_on_page(&site)
            + aries_core::content_blocker::blocked_on_page(&format!("www.{site}"))
    })
}

/// True when blocking is paused for the site of `url`.
pub fn is_paused_for(url: &str) -> bool {
    aries_core::content_blocker::is_page_paused(url)
}

/// Pauses or resumes blocking for the site of `url` (site panel switch).
pub fn set_paused_for(url: &str, paused: bool) {
    let Some(site) = site_of(url) else {
        return;
    };
    set_site_paused(&site, paused);
    announce();
}

fn set_site_paused(site: &str, paused: bool) {
    let mut store = lock(site_store());
    store.paused.retain(|item| item != site);
    if paused {
        store.paused.push(site.to_owned());
    }
    aries_core::content_blocker::set_site_paused(site, paused);
    save_site_store(&store);
}

// ---------------------------------------------------------------------------
// Daily counts
// ---------------------------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
struct DayCounts {
    /// Engine counter at the last sample (resets with each launch).
    #[serde(skip)]
    last_total: u64,
    /// Days since the Unix epoch (UTC) to blocked requests.
    days: BTreeMap<u64, u64>,
}

fn day_counts() -> &'static Mutex<DayCounts> {
    static COUNTS: OnceLock<Mutex<DayCounts>> = OnceLock::new();
    COUNTS.get_or_init(|| {
        let path = crate::settings::config_dir().join("blocker-stats.json");
        let counts = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Mutex::new(counts)
    })
}

/// Adds what the engine blocked since the last call to today's count.
fn sample_stats() {
    let total = aries_core::content_blocker::blocked_total();
    let mut counts = lock(day_counts());
    let delta = total.saturating_sub(counts.last_total);
    counts.last_total = total;
    if delta == 0 {
        return;
    }
    let today = now_unix() / 86_400;
    *counts.days.entry(today).or_insert(0) += delta;
    // Keep about a month.
    let oldest = today.saturating_sub(30);
    counts.days.retain(|day, _| *day >= oldest);
    if let Ok(text) = serde_json::to_vec(&*counts) {
        let path = crate::settings::config_dir().join("blocker-stats.json");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = write_atomic(&path, &text);
    }
}

/// `blocker_stats`: today, the last seven days, and each of those days.
pub fn stats_view() -> Value {
    sample_stats();
    let counts = lock(day_counts());
    let today = now_unix() / 86_400;
    let days: Vec<u64> = (0..7)
        .rev()
        .map(|back| counts.days.get(&today.saturating_sub(back)).copied().unwrap_or(0))
        .collect();
    json!({
        "today": days.last().copied().unwrap_or(0),
        "last7Days": days.iter().sum::<u64>(),
        "days": days,
    })
}

// ---------------------------------------------------------------------------
// Status for the Settings page
// ---------------------------------------------------------------------------

fn announce() {
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit("aries:blocker-status", status_view());
    }
}

/// `blocker_status`: the upstream UI's `BlockerStatusView`.
pub fn status_view() -> Value {
    let enabled = aries_core::content_blocker::is_enabled();
    let ready = aries_core::content_blocker::is_ready();
    let state = lock(&STATE);
    let refreshing = state.phase == SourcePhase::Refreshing;
    let protection = if !enabled {
        "disabled"
    } else if ready && state.failure.is_none() {
        "active"
    } else if ready {
        "degraded"
    } else if refreshing || state.phase == SourcePhase::Idle {
        "pending"
    } else {
        "unavailable"
    };
    let phase = if ready {
        "ready"
    } else if refreshing {
        "installing"
    } else if state.phase == SourcePhase::Failed {
        "failed"
    } else {
        "uninitialized"
    };
    let generation = state.generation.to_string();
    let site = state.focus.as_ref().map(|(tab, site)| {
        let store = lock(site_store());
        let paused = store.paused.iter().any(|item| item == site);
        let hides: Vec<Value> = store
            .hides
            .iter()
            .filter(|hide| &hide.site == site)
            .map(|hide| json!({ "id": hide.id, "label": hide.label, "enabled": hide.enabled }))
            .collect();
        json!({
            "context": {
                "profile": PROFILE,
                "tab": tab.to_string(),
                "site": site,
                "revision": generation,
            },
            "paused": paused,
            "private_session": false,
            "ready": ready,
            "busy": refreshing,
            "hides": hides,
        })
    });
    let created = state.installed;
    let expires = state.installed.map(|installed| installed + REFRESH.as_secs());
    let stale = state.installed.map(|installed| now_unix() >= installed + REFRESH.as_secs());
    json!({
        "site": site,
        "projection_revision": format!("{}:{}", generation, state.last_attempt.unwrap_or(0)),
        "protection": protection,
        "phase": phase,
        "preference": "authoritative",
        "config_revision": generation,
        "desired_enabled": enabled,
        "applied_enabled": enabled && ready,
        "desired_generation": generation,
        "retained_generation": if ready { Some(generation.clone()) } else { None },
        "failure": null,
        "retryable": state.failure.is_some() && !refreshing,
        "retries_remaining": if state.failure.is_some() { 1 } else { 0 },
        "applied_coverage": null,
        "runtime_diagnostics": null,
        "source_phase": state.phase.name(),
        "source_failure": state.failure,
        "source_package_revision": null,
        "source_installed_revision": if ready { Some(generation.clone()) } else { None },
        "source_package_provenance": null,
        "source_installed_provenance": if ready { Some("official_https") } else { None },
        "source_identities": null,
        "source_package_created_unix": created.map(|v| v.to_string()),
        "source_package_expires_unix": expires.map(|v| v.to_string()),
        "source_package_stale": stale,
        "source_refresh_due": stale.unwrap_or(true),
        "source_count": if ready { Some(state.count) } else { None },
        "source_bytes": if ready { Some(state.bytes) } else { None },
        "source_activation_pending": false,
        "source_material_repair_pending": false,
        "source_material_repair_retry_pending": false,
        "source_repair_retry_pending": false,
        "source_last_refresh_attempt_unix": state.last_attempt.map(|v| v.to_string()),
        "source_refresh_operation": if refreshing { Some("refresh") } else { None },
        "can_enable": true,
        "can_refresh_sources": !refreshing,
    })
}

/// `blocker_site_change`: pause, retry, and the hand-picked hides of a site.
pub fn site_change(context: &Value, action: &Value) -> Result<bool, String> {
    let site = context
        .get("site")
        .and_then(Value::as_str)
        .filter(|site| !site.is_empty() && site.len() < 256)
        .ok_or("context.site is missing")?
        .to_owned();
    let kind = action
        .get("kind")
        .and_then(Value::as_str)
        .ok_or("action.kind is missing")?;
    let accepted = match kind {
        "pause" => {
            let paused = action
                .get("paused")
                .and_then(Value::as_bool)
                .ok_or("action.paused must be a boolean")?;
            set_site_paused(&site, paused);
            true
        }
        "retry" => {
            let generation = lock(&STATE).failed_generation.unwrap_or(0).to_string();
            retry(&generation)
        }
        "set_hide_enabled" => {
            let id = action.get("id").and_then(Value::as_str).ok_or("action.id is missing")?;
            let enabled = action
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or("action.enabled must be a boolean")?;
            let mut store = lock(site_store());
            let found = store
                .hides
                .iter_mut()
                .find(|hide| hide.id == id && hide.site == site)
                .map(|hide| hide.enabled = enabled)
                .is_some();
            if found {
                apply_hides(&store);
                save_site_store(&store);
            }
            found
        }
        "remove_hide" => {
            let id = action.get("id").and_then(Value::as_str).ok_or("action.id is missing")?;
            let mut store = lock(site_store());
            let before = store.hides.len();
            store.hides.retain(|hide| !(hide.id == id && hide.site == site));
            let found = store.hides.len() != before;
            if found {
                aries_core::content_blocker::set_personal_hides(&site, Vec::new());
                apply_hides(&store);
                save_site_store(&store);
            }
            found
        }
        "save_selection" => {
            let session = action.get("session").and_then(Value::as_str).unwrap_or("");
            let selector = action
                .get("selection")
                .and_then(Value::as_str)
                .ok_or("action.selection is missing")?;
            save_selection(&site, session, selector)?
        }
        other => return Err(format!("unknown blocker site action: {other}")),
    };
    announce();
    Ok(accepted)
}

fn save_selection(site: &str, session: &str, selector: &str) -> Result<bool, String> {
    // The selector ends up inside a style rule, so it must not be able to
    // close the rule or start another.
    if selector.is_empty()
        || selector.len() > MAX_SELECTOR
        || selector.contains(['{', '}', ';', '<', '@', '\n', '\r'])
    {
        return Err("that element cannot be hidden".into());
    }
    let label = lock(&PICKS)
        .get(session)
        .filter(|pick| pick.identity == selector)
        .map_or_else(|| selector.to_owned(), |pick| pick.label.clone());
    let mut store = lock(site_store());
    if store.hides.iter().filter(|hide| hide.site == site).count() >= MAX_HIDES_PER_SITE {
        return Err("too many hidden elements on this site".into());
    }
    if store
        .hides
        .iter()
        .any(|hide| hide.site == site && hide.selector == selector)
    {
        return Ok(true);
    }
    let existing = store.hides.len() as u64;
    store.hides.push(Hide {
        id: format!("{:x}", now_unix() ^ existing << 40),
        site: site.to_owned(),
        label,
        selector: selector.to_owned(),
        enabled: true,
    });
    apply_hides(&store);
    save_site_store(&store);
    Ok(true)
}

// ---------------------------------------------------------------------------
// Element picker
// ---------------------------------------------------------------------------

/// Runs a script in the page in front and returns its JSON value. The window
/// registers it with [`set_page_script_runner`]; page commands run on a
/// server thread, so the runner may block until the page answers.
type ScriptRunner = Box<dyn Fn(&str) -> Result<Value, String> + Send + Sync>;
static RUNNER: OnceLock<ScriptRunner> = OnceLock::new();

pub fn set_page_script_runner(runner: impl Fn(&str) -> Result<Value, String> + Send + Sync + 'static) {
    let _ = RUNNER.set(Box::new(runner));
}

struct Pick {
    identity: String,
    label: String,
}

static PICKS: Mutex<BTreeMap<String, Pick>> = Mutex::new(BTreeMap::new());

/// Installs the picker overlay: hover outlines an element, click chooses it.
const PICKER_START: &str = r#"(()=>{
if(window.__ariesPicker){window.__ariesPicker.stop();}
const esc=s=>String(s).replace(/[^A-Za-z0-9_-]/g,c=>'\\'+c);
const box=document.createElement('div');
box.style.cssText='position:fixed;pointer-events:none;z-index:2147483647;border:2px solid #4c8dff;background:rgba(76,141,255,.18);display:none;border-radius:3px';
document.documentElement.appendChild(box);
const st={identity:null,label:'',count:0,positional:false,el:null,preview:false};
function unique(sel){try{return document.querySelectorAll(sel).length}catch(e){return 0}}
function build(el){
  if(el.id&&unique('#'+esc(el.id))===1)return{sel:'#'+esc(el.id),pos:false};
  const parts=[];let pos=false;let e=el;
  while(e&&e.nodeType===1&&e!==document.documentElement&&parts.length<6){
    let p=e.localName;
    const cls=[...e.classList].filter(c=>c.length<40&&!/\d{3,}/.test(c)).slice(0,2);
    if(cls.length)p+=cls.map(c=>'.'+esc(c)).join('');
    parts.unshift(p);
    const sel=parts.join(' > ');
    if(unique(sel)===1)return{sel,pos};
    const par=e.parentElement;
    if(par){const same=[...par.children].filter(x=>x.localName===e.localName);
      if(same.length>1&&!cls.length){parts[0]=e.localName+':nth-of-type('+(same.indexOf(e)+1)+')';pos=true;}}
    e=e.parentElement;
  }
  return{sel:parts.join(' > '),pos};
}
function move(ev){const el=document.elementFromPoint(ev.clientX,ev.clientY);
  if(!el||el===box||el===document.documentElement||el===document.body){box.style.display='none';return;}
  st.el=el;const r=el.getBoundingClientRect();
  box.style.cssText+=';display:block;left:'+r.left+'px;top:'+r.top+'px;width:'+r.width+'px;height:'+r.height+'px';}
function pick(ev){ev.preventDefault();ev.stopPropagation();if(!st.el)return;
  const b=build(st.el);st.identity=b.sel;st.positional=b.pos;st.count=unique(b.sel);
  st.label=st.el.localName+(st.el.classList.length?'.'+st.el.classList[0]:'');}
const st2=document.createElement('style');st2.setAttribute('data-aries-picker','');
document.documentElement.appendChild(st2);
document.addEventListener('mousemove',move,true);
document.addEventListener('click',pick,true);
window.__ariesPicker={state:st,
  read(){return st.identity?{identity:st.identity,label:st.label,count:st.count,positional:st.positional}:null},
  preview(on){st.preview=on;st2.textContent=on&&st.identity?st.identity+'{display:none!important}':''},
  stop(){document.removeEventListener('mousemove',move,true);document.removeEventListener('click',pick,true);box.remove();st2.remove();delete window.__ariesPicker;}};
return true;})()"#;

fn run_picker_script(script: &str) -> Result<Value, String> {
    let runner = RUNNER
        .get()
        .ok_or("the element picker needs a page in front")?;
    let value = runner(script)?;
    // The protocol wraps the value as {"result": {"value": ...}}.
    Ok(value
        .pointer("/result/value")
        .or_else(|| value.get("value"))
        .cloned()
        .unwrap_or(value))
}

/// `blocker_picker`: start, read, preview and stop the element picker.
pub fn picker(_context: &Value, action: &Value) -> Result<Value, String> {
    let kind = action
        .get("kind")
        .and_then(Value::as_str)
        .ok_or("action.kind is missing")?;
    match kind {
        "start" => {
            run_picker_script(PICKER_START)?;
            let session = format!("{:x}", now_unix());
            lock(&PICKS).clear();
            Ok(json!({ "session": session, "active": true, "selection": null }))
        }
        "read" => {
            let session = session_of(action)?;
            let value = run_picker_script("(window.__ariesPicker?window.__ariesPicker.read():undefined)")?;
            let selection = match value.get("identity").and_then(Value::as_str) {
                Some(identity) => {
                    let label = value.get("label").and_then(Value::as_str).unwrap_or(identity);
                    lock(&PICKS).insert(
                        session.clone(),
                        Pick { identity: identity.to_owned(), label: label.to_owned() },
                    );
                    json!({
                        "identity": identity,
                        "label": label,
                        "count": value.get("count").and_then(Value::as_u64).unwrap_or(0),
                        "positional": value.get("positional").and_then(Value::as_bool).unwrap_or(false),
                    })
                }
                None => Value::Null,
            };
            Ok(json!({ "session": session, "active": true, "selection": selection }))
        }
        "preview" => {
            let session = session_of(action)?;
            let enabled = action.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            run_picker_script(&format!(
                "(window.__ariesPicker&&window.__ariesPicker.preview({enabled}),true)"
            ))?;
            Ok(json!({ "session": session, "active": true, "selection": null }))
        }
        "stop" => {
            let session = session_of(action)?;
            let _ = run_picker_script("(window.__ariesPicker&&window.__ariesPicker.stop(),true)");
            lock(&PICKS).remove(&session);
            Ok(json!({ "session": session, "active": false, "selection": null }))
        }
        other => Err(format!("unknown picker action: {other}")),
    }
}

fn session_of(action: &Value) -> Result<String, String> {
    action
        .get("session")
        .and_then(Value::as_str)
        .filter(|session| !session.is_empty() && session.len() < 64)
        .map(str::to_owned)
        .ok_or_else(|| "action.session is missing".to_owned())
}
