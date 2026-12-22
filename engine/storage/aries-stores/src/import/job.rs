//! Runs one import on a worker thread and reports progress.
//!
//! The shapes serialise exactly as the upstream UI pages expect them
//! (`ImportJobView`, `ImportKindProgressView`, `ImportSourceView`), so the
//! page-command layer can send them as they are.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::passwords::{self, PasswordSink};
use super::{
    Browser, ImportError, ImportNode, Locations, MAX_ICONS, bookmarks, discover, essentials,
    history, https_origin, icons, is_importable_url,
};
use crate::Stores;
use crate::db::now;

/// What can be imported. The page offers the first three; the rest are used
/// by callers that ask for them by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Essentials,
    Bookmarks,
    History,
    Cookies,
    Passwords,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Queued,
    Running,
    Done,
    Partial,
    Failed,
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Problem {
    Busy,
    Permission,
    Unreadable,
    Missing,
    Storage,
}

impl From<ImportError> for Problem {
    fn from(error: ImportError) -> Problem {
        match error {
            ImportError::Missing => Problem::Missing,
            ImportError::Permission => Problem::Permission,
            ImportError::Busy => Problem::Busy,
            ImportError::Unreadable => Problem::Unreadable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindProgress {
    pub kind: Kind,
    pub state: State,
    pub done: u64,
    pub total: Option<u64>,
    pub problem: Option<Problem>,
}

/// The running (or last) import, whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobView {
    pub source: String,
    pub profile: String,
    pub kinds: Vec<KindProgress>,
    pub finished: bool,
    pub cancelled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProfileView {
    pub id: String,
    pub name: String,
}

/// One browser found on this device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SourceView {
    pub id: String,
    pub browser: String,
    pub name: String,
    pub profiles: Vec<ProfileView>,
    pub kinds: Vec<Kind>,
    pub needs_permission: bool,
}

/// Browsers on this device with something to import.
pub fn sources(locations: &Locations) -> Vec<SourceView> {
    discover(locations)
        .into_iter()
        .map(|source| {
            let mut kinds = Vec::new();
            if source.profiles.iter().any(|profile| profile.essentials) {
                kinds.push(Kind::Essentials);
            }
            if source.profiles.iter().any(|profile| profile.bookmarks) {
                kinds.push(Kind::Bookmarks);
            }
            if source.profiles.iter().any(|profile| profile.history) {
                kinds.push(Kind::History);
            }
            SourceView {
                id: source.browser.id().to_owned(),
                browser: source.browser.id().to_owned(),
                name: source.browser.name().to_owned(),
                profiles: source
                    .profiles
                    .into_iter()
                    .map(|profile| ProfileView { id: profile.id, name: profile.name })
                    .collect(),
                kinds,
                needs_permission: source.needs_permission,
            }
        })
        .collect()
}

/// Where imported data goes.
#[derive(Clone)]
pub struct Targets {
    pub stores: Stores,
    /// The password manager. Without it the passwords kind is skipped.
    pub passwords: Option<Arc<dyn PasswordSink>>,
    /// The Aries profile that receives cookies, already open (the window
    /// opens it once at start-up and keeps it for its own lifetime). Without
    /// it the cookies kind is skipped. Because this is the same open handle
    /// the running engine already holds, importing cookies never has to
    /// lock the destination profile a second time, so it works while Aries
    /// itself is running -- there is nothing to wait for on the destination
    /// side. The *source* browser's files are always safe to read while it
    /// runs too: `aries-cookie-import` snapshots them to a private temp copy
    /// before reading (see `chrome::import_cookies` / `firefox::import_cookies`).
    pub cookie_profile: Option<Arc<aries_browser_profile::BrowserProfile>>,
}

pub type Notify = Arc<dyn Fn(&JobView) + Send + Sync>;

struct Running {
    view: Mutex<JobView>,
    cancel: AtomicBool,
}

/// At most one import at a time.
#[derive(Default)]
pub struct ImportManager {
    current: Mutex<Option<Arc<Running>>>,
}

fn order(kind: Kind) -> u8 {
    match kind {
        Kind::Essentials => 0,
        Kind::Bookmarks => 1,
        Kind::History => 2,
        Kind::Cookies => 3,
        Kind::Passwords => 4,
    }
}

fn count_links(nodes: &[ImportNode]) -> u64 {
    nodes
        .iter()
        .map(|node| match node {
            ImportNode::Link { .. } => 1,
            ImportNode::Folder { children, .. } => count_links(children),
        })
        .sum()
}

fn collect_urls(nodes: &[ImportNode], out: &mut Vec<String>) {
    for node in nodes {
        match node {
            ImportNode::Link { url, .. } => out.push(url.clone()),
            ImportNode::Folder { children, .. } => collect_urls(children, out),
        }
    }
}

/// Result of one kind: how many were added, how many were found, and whether
/// the source was only read in part.
struct Outcome {
    done: u64,
    total: Option<u64>,
    partial: bool,
}

impl ImportManager {
    pub fn new() -> ImportManager {
        ImportManager::default()
    }

    /// Whether an import is running now.
    pub fn busy(&self) -> bool {
        self.current.lock().as_ref().is_some_and(|job| !job.view.lock().finished)
    }

    /// The running or most recent import.
    pub fn view(&self) -> Option<JobView> {
        self.current.lock().as_ref().map(|job| job.view.lock().clone())
    }

    /// Asks the running import to stop after the step it is on.
    pub fn cancel(&self) -> bool {
        match self.current.lock().as_ref() {
            Some(job) if !job.view.lock().finished => {
                job.cancel.store(true, Ordering::SeqCst);
                true
            }
            _ => false,
        }
    }

    /// Starts importing `kinds` from one profile. Returns `false` when another
    /// import is running, the browser or profile is unknown, or `kinds` is
    /// empty. `notify` is called from the worker thread after every change.
    pub fn start(
        &self,
        locations: Locations,
        targets: Targets,
        source: &str,
        profile: &str,
        kinds: &[Kind],
        notify: Notify,
    ) -> bool {
        let Some(browser) = Browser::from_id(source) else {
            return false;
        };
        let known = super::source(&locations, browser)
            .is_some_and(|found| found.profiles.iter().any(|candidate| candidate.id == profile));
        let mut wanted: Vec<Kind> = kinds.iter().copied().collect::<HashSet<_>>().into_iter().collect();
        wanted.sort_by_key(|kind| order(*kind));
        if !known || wanted.is_empty() {
            return false;
        }
        let mut current = self.current.lock();
        if current.as_ref().is_some_and(|job| !job.view.lock().finished) {
            return false;
        }
        let job = Arc::new(Running {
            view: Mutex::new(JobView {
                source: source.to_owned(),
                profile: profile.to_owned(),
                kinds: wanted
                    .iter()
                    .map(|kind| KindProgress {
                        kind: *kind,
                        state: State::Queued,
                        done: 0,
                        total: None,
                        problem: None,
                    })
                    .collect(),
                finished: false,
                cancelled: false,
            }),
            cancel: AtomicBool::new(false),
        });
        *current = Some(job.clone());
        drop(current);
        let profile = profile.to_owned();
        let worker = job.clone();
        let spawned = std::thread::Builder::new()
            .name("aries-import".into())
            .spawn(move || run(worker, locations, targets, browser, profile, wanted, notify));
        if spawned.is_err() {
            // No thread: do not leave a job that never finishes.
            job.view.lock().finished = true;
            return false;
        }
        true
    }
}

fn run(
    job: Arc<Running>,
    locations: Locations,
    targets: Targets,
    browser: Browser,
    profile: String,
    kinds: Vec<Kind>,
    notify: Notify,
) {
    let update = |change: &mut dyn FnMut(&mut JobView)| {
        let snapshot = {
            let mut view = job.view.lock();
            change(&mut view);
            view.clone()
        };
        notify(&snapshot);
    };
    // Addresses seen, newest first, to look up their icons at the end.
    let mut seen_urls: Vec<String> = Vec::new();

    for (index, kind) in kinds.iter().enumerate() {
        if job.cancel.load(Ordering::SeqCst) {
            update(&mut |view: &mut JobView| {
                view.cancelled = true;
                for entry in view.kinds.iter_mut().skip(index) {
                    entry.state = State::Skipped;
                }
            });
            break;
        }
        update(&mut |view: &mut JobView| view.kinds[index].state = State::Running);
        let result = run_kind(*kind, &locations, &targets, browser, &profile, &mut seen_urls);
        update(&mut |view: &mut JobView| {
            let entry = &mut view.kinds[index];
            match &result {
                Ok(Some(outcome)) => {
                    entry.done = outcome.done;
                    entry.total = outcome.total;
                    entry.state = if outcome.partial { State::Partial } else { State::Done };
                }
                Ok(None) => entry.state = State::Skipped,
                Err(problem) => {
                    entry.state = State::Failed;
                    entry.problem = Some(*problem);
                }
            }
        });
    }

    // Icons the other browser already has, for the addresses just imported.
    if !seen_urls.is_empty() && !job.cancel.load(Ordering::SeqCst) {
        let mut origins = Vec::new();
        let mut unique = HashSet::new();
        for url in &seen_urls {
            if let Some(origin) = https_origin(url)
                && unique.insert(origin.clone())
            {
                origins.push(origin);
                if origins.len() >= MAX_ICONS {
                    break;
                }
            }
        }
        if let Ok(found) = icons(&locations, browser, &profile, &origins) {
            for icon in found {
                let _ = targets.stores.favicons.put_if_missing(&icon.origin, &icon.bytes);
            }
        }
    }
    update(&mut |view: &mut JobView| view.finished = true);
}

/// `Ok(None)` means skipped (nothing to receive the data).
fn run_kind(
    kind: Kind,
    locations: &Locations,
    targets: &Targets,
    browser: Browser,
    profile: &str,
    seen_urls: &mut Vec<String>,
) -> Result<Option<Outcome>, Problem> {
    let stores = &targets.stores;
    match kind {
        Kind::Essentials => {
            let found = essentials(locations, browser, profile)?;
            let before = stores.pinned.list(true).map_err(|_| Problem::Storage)?.len();
            let mut total = 0u64;
            for site in found.iter().filter(|site| is_importable_url(&site.url)) {
                total += 1;
                stores.pinned.add(&site.url, &site.title, true).map_err(|_| Problem::Storage)?;
                seen_urls.push(site.url.clone());
            }
            let after = stores.pinned.list(true).map_err(|_| Problem::Storage)?.len();
            Ok(Some(Outcome { done: (after - before) as u64, total: Some(total), partial: false }))
        }
        Kind::Bookmarks => {
            let (nodes, partial) = bookmarks(locations, browser, profile)?;
            let total = count_links(&nodes);
            collect_urls(&nodes, seen_urls);
            let title = format!("Imported from {}", browser.name());
            let added = stores.bookmarks.import_nodes(&title, &nodes).map_err(|_| Problem::Storage)?;
            Ok(Some(Outcome { done: added as u64, total: Some(total), partial }))
        }
        Kind::History => {
            let visits = history(locations, browser, profile, now())?;
            seen_urls.extend(visits.iter().map(|visit| visit.url.clone()));
            let added = stores.history.import_visits(&visits).map_err(|_| Problem::Storage)?;
            Ok(Some(Outcome { done: added as u64, total: Some(visits.len() as u64), partial: false }))
        }
        Kind::Cookies => {
            let Some(target) = &targets.cookie_profile else {
                return Ok(None);
            };
            let dir = super::profile_dir(locations, browser, profile)?;
            let key = if browser.is_chromium_family() {
                Some(aries_cookie_import::ChromeCryptoKey::Base64(
                    STANDARD.encode(passwords::chromium_keys(browser).best()),
                ))
            } else {
                None
            };
            let includes: aries_cookie_import::ImportIncludes =
                "cookies".parse().map_err(|_| Problem::Storage)?;
            // `profile_dir` here only has to satisfy `ImportRequest`'s shape; the
            // destination is `target`'s already-open partition, passed to
            // `import_into_partition` below, which never locks it again.
            let request = aries_cookie_import::ImportRequest {
                profile_dir: &dir,
                includes,
                chrome_profile_dir: key.as_ref().map(|_| dir.as_path()),
                chrome_crypto_key: key.as_ref(),
                firefox_profile_dir: key.is_none().then_some(dir.as_path()),
                cookie_jars: &[],
            };
            let summary =
                aries_cookie_import::import_into_partition(&target.default_partition(), &request)
                    .map_err(|_| Problem::Storage)?;
            Ok(Some(Outcome {
                done: summary.cookies as u64,
                total: Some((summary.cookies + summary.cookies_rejected) as u64),
                partial: summary.cookies_rejected > 0,
            }))
        }
        Kind::Passwords => {
            let Some(sink) = &targets.passwords else {
                return Ok(None);
            };
            let read = passwords::read(locations, browser, profile)?;
            let total = (read.logins.len() + read.undecryptable) as u64;
            let added = sink.add_imported(read.logins).map_err(|_| Problem::Storage)?;
            Ok(Some(Outcome { done: added as u64, total: Some(total), partial: read.undecryptable > 0 }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_serialise_as_the_page_expects() {
        let view = JobView {
            source: "chrome".into(),
            profile: "Default".into(),
            kinds: vec![KindProgress {
                kind: Kind::Bookmarks,
                state: State::Partial,
                done: 3,
                total: None,
                problem: Some(Problem::Busy),
            }],
            finished: false,
            cancelled: false,
        };
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["kinds"][0]["kind"], "bookmarks");
        assert_eq!(json["kinds"][0]["state"], "partial");
        assert_eq!(json["kinds"][0]["problem"], "busy");
        assert!(json["kinds"][0]["total"].is_null());
    }

    #[test]
    fn unknown_source_or_empty_kinds_are_refused() {
        let manager = ImportManager::new();
        let locations = Locations::from_env().unwrap();
        let targets = Targets {
            stores: Stores::open_in_memory().unwrap(),
            passwords: None,
            cookie_profile: None,
        };
        let notify: Notify = Arc::new(|_| {});
        assert!(!manager.start(locations.clone(), targets.clone(), "netscape", "x", &[Kind::History], notify.clone()));
        assert!(!manager.start(locations, targets, "chrome", "x", &[], notify));
        assert!(!manager.cancel());
    }
}
