//! The cookie hub: the one owner of the profile's cookies in the browser
//! process when pages run in renderer processes.
//!
//! Every renderer has a copy of the jar in process (see
//! `aries_cookie_jar::set_process_cookie_sink`); the browser keeps the
//! authoritative jar here, writes it to the profile's cookie database, hands a
//! snapshot to each new renderer and relays every change to the other
//! renderers. Cookie manager actions ("forget this site", "clear browsing
//! data") work on this jar and are relayed the same way, so a change shows in
//! every open tab at once.
//!
//! The hub holds the profile lock: renderer processes never open the profile
//! themselves (they keep their other storage in memory).

use std::{
    cell::Cell,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use anyhow::{Context, Result};
use aries_browser_profile::{BrowserProfile, COOKIE_DATABASE_RELATIVE_PATH};
use aries_cookie_jar::{
    BrowserCookieObserver, SharedBrowserCookieStore, StoredCookieMutation,
    new_shared_browser_cookie_store,
};

type Broadcast = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

struct Hub {
    store: SharedBrowserCookieStore,
    // Behind mutexes so the hub can sit in a static whatever the thread rules of these types are.
    database: Mutex<Option<aries_cookie_db::CookieDatabase>>,
    // Kept alive: the profile lock and the database's runtime.
    _keep: Mutex<(Option<BrowserProfile>, Option<aries_sqlite::Runtime>)>,
}

static HUB: Mutex<Option<Arc<Hub>>> = Mutex::new(None);
static BROADCAST: OnceLock<Mutex<Option<Broadcast>>> = OnceLock::new();

thread_local! {
    /// Set while a change from a renderer is applied, so it is not broadcast
    /// a second time (the sender relays it to the others itself).
    static FROM_RENDERER: Cell<bool> = const { Cell::new(false) };
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn current() -> Option<Arc<Hub>> {
    lock(&HUB).clone()
}

/// Sends changes made in the browser itself (cookie manager) to the caller,
/// which relays them to the renderers. Set once, before `open`.
pub fn set_broadcast(sink: impl Fn(Vec<u8>) + Send + Sync + 'static) {
    let cell = BROADCAST.get_or_init(|| Mutex::new(None));
    *lock(cell) = Some(Arc::new(sink));
}

#[derive(Debug)]
struct LocalChanges;

impl BrowserCookieObserver for LocalChanges {
    fn changed(&self, change: StoredCookieMutation) {
        if FROM_RENDERER.with(Cell::get) {
            return;
        }
        let sink = BROADCAST.get().and_then(|cell| lock(cell).clone());
        if let Some(sink) = sink {
            sink(aries_cookie_jar::mutation_to_bytes(&change));
        }
    }
}

/// Opens the hub. With a profile folder the cookies are read from and written
/// to its cookie database (this process takes the profile lock); without one
/// they live in memory. Call once, before the first renderer starts.
pub fn open(profile_dir: Option<&Path>) -> Result<()> {
    let mut slot = lock(&HUB);
    if slot.is_some() {
        return Ok(());
    }
    let hub = match profile_dir {
        Some(dir) => {
            let runtime = aries_sqlite::Runtime::new().context("start the cookie database runtime")?;
            let profile = BrowserProfile::open(dir).context("open the profile for cookies")?;
            let path = {
                let partition = profile.default_partition();
                partition.ensure_directory()?;
                partition.partition_root().join(COOKIE_DATABASE_RELATIVE_PATH)
            };
            let (store, database) = aries_cookie_db::CookieDatabase::deferred(
                path,
                aries_sqlite::OpenMode::Create,
                runtime.handle(),
            )
            .context("open the cookie database")?;
            Hub {
                store,
                database: Mutex::new(Some(database)),
                _keep: Mutex::new((Some(profile), Some(runtime))),
            }
        }
        None => Hub {
            store: new_shared_browser_cookie_store(),
            database: Mutex::new(None),
            _keep: Mutex::new((None, None)),
        },
    };
    // Load now (it also attaches the writer), then watch local changes.
    {
        let mut jar = hub.store.lock().map_err(|error| anyhow::anyhow!("{error}"))?;
        jar.add_mirror_observer(Arc::new(LocalChanges));
    }
    *slot = Some(Arc::new(hub));
    Ok(())
}

/// True when the hub is open (renderers share cookies through it).
pub fn is_open() -> bool {
    current().is_some()
}

/// Writes pending cookies to disk and releases the profile.
pub fn close() {
    let hub = lock(&HUB).take();
    if let Some(hub) = hub
        && let Some(database) = lock(&hub.database).as_ref()
    {
        if let Err(error) = database.flush() {
            eprintln!("aries: could not save cookies: {error}");
        }
        let _ = database.close();
    }
}

/// Writes pending cookies to disk now.
pub fn flush() {
    if let Some(hub) = current()
        && let Some(database) = lock(&hub.database).as_ref()
        && let Err(error) = database.flush()
    {
        eprintln!("aries: could not save cookies: {error}");
    }
}

/// All cookies as bytes, for a renderer that just started.
pub fn snapshot_bytes() -> Option<Vec<u8>> {
    let hub = current()?;
    let mut jar = hub.store.lock().ok()?;
    Some(aries_cookie_jar::cookies_to_bytes(&jar.cookies()))
}

/// Applies one change a renderer made. Returns false for malformed bytes or
/// when the hub is not open.
pub fn apply_bytes(bytes: &[u8]) -> bool {
    let Some(hub) = current() else { return false };
    let Some(mutation) = aries_cookie_jar::mutation_from_bytes(bytes) else { return false };
    let Ok(mut jar) = hub.store.lock() else { return false };
    FROM_RENDERER.with(|flag| flag.set(true));
    jar.apply_mirrored_mutation(mutation);
    FROM_RENDERER.with(|flag| flag.set(false));
    true
}

/// Sites (registrable domain) that have cookies, with how many.
pub fn sites() -> Vec<(String, usize)> {
    let Some(hub) = current() else { return Vec::new() };
    let Ok(mut jar) = hub.store.lock() else { return Vec::new() };
    jar.cookie_site_data()
        .into_iter()
        .map(|site| (site.name, site.cookie_count))
        .collect()
}

/// Deletes the cookies of these sites (and their subdomains) and relays the
/// change to every renderer. Returns how many cookies were removed.
pub fn clear_cookies_for_sites(sites: &[String]) -> usize {
    let Some(hub) = current() else { return 0 };
    let Ok(mut jar) = hub.store.lock() else { return 0 };
    let names: Vec<&str> = sites.iter().map(String::as_str).collect();
    jar.clear_cookies_for_sites(&names)
}

/// Deletes the cookies created in the last `seconds` (`None`: all) and relays
/// the change to every renderer. Returns how many cookies were removed.
pub fn clear_recent_cookies(seconds: Option<u64>) -> usize {
    let Some(hub) = current() else { return 0 };
    let Ok(mut jar) = hub.store.lock() else { return 0 };
    jar.clear_cookies_created_within(seconds)
}

/// Empties the profile's HTTP cache folder ("Clear browsing data"). Nothing
/// to do without a profile folder (the cache then lives in memory).
pub fn clear_http_cache() -> Result<()> {
    let hub = current().context("the profile is not open")?;
    let root = lock(&hub._keep)
        .0
        .as_ref()
        .map(|profile| profile.default_partition().http_cache_root().to_path_buf());
    match root {
        Some(root) => aries_fetch::clear_http_cache_root(root, None),
        None => Ok(()),
    }
}

// ---- Renderer side ------------------------------------------------------------------

/// In a renderer process: every change the process's cookie jar makes goes to
/// `sink` as bytes (queue them; the sink runs with the jar locked). Call once,
/// before the first page is created.
pub fn install_renderer_sink(sink: impl Fn(Vec<u8>) + Send + Sync + 'static) {
    aries_cookie_jar::set_process_cookie_sink(sink);
}

/// In a renderer process: applies one change that came from the hub.
/// Returns false for malformed bytes.
pub fn apply_renderer_change(bytes: &[u8]) -> bool {
    aries_cookie_jar::apply_process_cookie_bytes(bytes)
}

/// In a renderer process: applies the hub's snapshot (all cookies).
/// Returns false for malformed bytes.
pub fn apply_renderer_snapshot(bytes: &[u8]) -> bool {
    aries_cookie_jar::apply_process_cookie_snapshot(bytes)
}
