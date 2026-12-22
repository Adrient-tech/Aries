//! Change detection for `FileSystemObserver`.
//!
//! A *scanner* produces a [`Snapshot`] of the observed tree (a real directory
//! through [`DiskScanner`], or any other source such as the origin private file
//! system through a caller-supplied [`Scanner`]). A background thread rescans
//! every watched tree on a timer and turns the difference between two snapshots
//! into [`Change`] records ([`diff`]). Pages collect them with [`drain`].
//!
//! Polling is used on purpose: it behaves the same on every platform, needs no
//! extra system handles, and the cost is bounded:
//!
//! * at most [`MAX_WATCHES`] watches per process;
//! * at most [`MAX_ENTRIES`] entries and [`MAX_DEPTH`] levels per tree. A tree
//!   over the limit reports one `unknown` change instead of guessing at removals;
//! * the rescan interval is `max(300 ms, 10 x the last scan time)`, growing to
//!   2 s while nothing changes and dropping back when something does;
//! * symbolic links are listed but never followed;
//! * at most [`MAX_QUEUED_BATCHES`] undelivered batches per watch.
//!
//! The thread starts with the first watch and exits when the last one is removed.

use parking_lot::{Condvar, Mutex};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

pub const MAX_WATCHES: usize = 64;
pub const MAX_ENTRIES: usize = 20_000;
pub const MAX_DEPTH: usize = 32;
pub const MAX_QUEUED_BATCHES: usize = 1024;
const MIN_INTERVAL: Duration = Duration::from_millis(300);
const MAX_IDLE_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Kind {
    File,
    Directory,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    /// Stable across renames inside the tree (inode or catalog id); `None` when unknown.
    pub identity: Option<u64>,
    /// Changes whenever the content changes (0 for directories).
    pub version: u64,
    pub size: u64,
}

/// The state of one observed tree. Keys are path components relative to the
/// observed root; the empty path is the root itself.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Snapshot {
    pub entries: BTreeMap<Vec<String>, Entry>,
    /// The entry limit cut the listing short.
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeKind {
    Appeared,
    Disappeared,
    Modified,
    Moved,
    /// Changes happened that could not be described (too many entries, lost records).
    Unknown,
    /// Observation stopped because the tree could no longer be read.
    Errored,
}

impl ChangeKind {
    /// The `FileSystemChangeRecord.type` string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Appeared => "appeared",
            Self::Disappeared => "disappeared",
            Self::Modified => "modified",
            Self::Moved => "moved",
            Self::Unknown => "unknown",
            Self::Errored => "errored",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    pub kind: ChangeKind,
    /// Components relative to the observed root. For `Moved`, the new location.
    pub path: Vec<String>,
    pub moved_from: Option<Vec<String>>,
    pub entry_kind: Kind,
}

/// Compares two snapshots. Moves are recognised by an unchanged identity.
pub fn diff(old: &Snapshot, new: &Snapshot) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut gone: Vec<(&Vec<String>, &Entry)> = Vec::new();
    let mut fresh: Vec<(&Vec<String>, &Entry)> = Vec::new();
    for (path, entry) in &old.entries {
        match new.entries.get(path) {
            None => gone.push((path, entry)),
            Some(current) if current.kind != entry.kind => {
                gone.push((path, entry));
                fresh.push((path, current));
            }
            Some(current) => {
                if current.kind == Kind::File
                    && (current.version != entry.version || current.size != entry.size)
                {
                    changes.push(Change {
                        kind: ChangeKind::Modified,
                        path: path.clone(),
                        moved_from: None,
                        entry_kind: Kind::File,
                    });
                }
            }
        }
    }
    for (path, entry) in &new.entries {
        if !old.entries.contains_key(path) {
            fresh.push((path, entry));
        }
    }

    // Pair a vanished and an appeared entry that are the same object.
    let mut paired_fresh = vec![false; fresh.len()];
    let mut unmatched_gone = Vec::new();
    for (path, entry) in gone {
        let found = entry.identity.and_then(|identity| {
            fresh.iter().enumerate().position(|(index, (_, candidate))| {
                !paired_fresh[index]
                    && candidate.identity == Some(identity)
                    && candidate.kind == entry.kind
            })
        });
        match found {
            Some(index) => {
                paired_fresh[index] = true;
                changes.push(Change {
                    kind: ChangeKind::Moved,
                    path: fresh[index].0.clone(),
                    moved_from: Some(path.clone()),
                    entry_kind: entry.kind,
                });
            }
            None => unmatched_gone.push((path, entry)),
        }
    }
    // A truncated listing hides entries, so "missing" proves nothing.
    let trust_removals = !old.truncated && !new.truncated;
    if trust_removals {
        for (path, entry) in unmatched_gone {
            changes.push(Change {
                kind: ChangeKind::Disappeared,
                path: path.clone(),
                moved_from: None,
                entry_kind: entry.kind,
            });
        }
    }
    for (index, (path, entry)) in fresh.into_iter().enumerate() {
        if !paired_fresh[index] {
            changes.push(Change {
                kind: ChangeKind::Appeared,
                path: path.clone(),
                moved_from: None,
                entry_kind: entry.kind,
            });
        }
    }
    if new.truncated && !old.truncated {
        changes.push(Change {
            kind: ChangeKind::Unknown,
            path: Vec::new(),
            moved_from: None,
            entry_kind: Kind::Directory,
        });
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path).then(a.kind.as_str().cmp(b.kind.as_str())));
    changes
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanError(pub String);

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Produces snapshots of one observed tree. Called from the watch thread and,
/// once, from the thread that starts the watch.
pub trait Scanner: Send + Sync {
    fn scan(&self) -> Result<Snapshot, ScanError>;
}

/// Scans a directory or file on disk.
pub struct DiskScanner {
    pub root: PathBuf,
    pub recursive: bool,
}

impl DiskScanner {
    pub fn new(root: impl Into<PathBuf>, recursive: bool) -> Self {
        Self { root: root.into(), recursive }
    }
}

fn entry_of(metadata: &std::fs::Metadata) -> Entry {
    let kind = if metadata.is_dir() { Kind::Directory } else { Kind::File };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
    let size = if kind == Kind::File { metadata.len() } else { 0 };
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        Some(metadata.ino() ^ metadata.dev().rotate_left(48))
    };
    #[cfg(not(unix))]
    let identity = None;
    Entry {
        kind,
        identity,
        version: if kind == Kind::File { modified ^ size.rotate_left(17) } else { 0 },
        size,
    }
}

impl Scanner for DiskScanner {
    fn scan(&self) -> Result<Snapshot, ScanError> {
        let mut snapshot = Snapshot::default();
        let metadata = match std::fs::symlink_metadata(&self.root) {
            Ok(metadata) => metadata,
            // The root is gone: an empty snapshot makes the root `disappeared`.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(snapshot),
            Err(error) => return Err(ScanError(error.to_string())),
        };
        snapshot.entries.insert(Vec::new(), entry_of(&metadata));
        if !metadata.is_dir() {
            return Ok(snapshot);
        }
        let mut pending: Vec<(PathBuf, Vec<String>)> = vec![(self.root.clone(), Vec::new())];
        while let Some((directory, prefix)) = pending.pop() {
            let listing = match std::fs::read_dir(&directory) {
                Ok(listing) => listing,
                // A subdirectory that vanished or is unreadable is skipped; only the root is fatal.
                Err(error) if !prefix.is_empty() => {
                    let _ = error;
                    continue;
                }
                Err(error) => return Err(ScanError(error.to_string())),
            };
            for item in listing.flatten() {
                if snapshot.entries.len() > MAX_ENTRIES {
                    snapshot.truncated = true;
                    return Ok(snapshot);
                }
                let Ok(metadata) = item.path().symlink_metadata() else { continue };
                let mut components = prefix.clone();
                components.push(item.file_name().to_string_lossy().into_owned());
                if self.recursive && metadata.is_dir() && prefix.len() + 1 < MAX_DEPTH {
                    pending.push((item.path(), components.clone()));
                }
                snapshot.entries.insert(components, entry_of(&metadata));
            }
        }
        Ok(snapshot)
    }
}

// ------------------------------------------------------------------ watching

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WatchError {
    TooManyWatches,
    Scan(ScanError),
}

impl std::fmt::Display for WatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyWatches => f.write_str("too many file system observers are active"),
            Self::Scan(error) => write!(f, "the tree could not be read: {error}"),
        }
    }
}

struct Watch {
    owner: u64,
    scanner: Box<dyn Scanner>,
    state: Mutex<WatchState>,
}

struct WatchState {
    last: Snapshot,
    queue: VecDeque<Vec<Change>>,
    overflowed: bool,
    interval: Duration,
    due: Instant,
    idle_scans: u32,
    stopped: bool,
}

struct Manager {
    watches: Mutex<HashMap<u64, Arc<Watch>>>,
    wake: Condvar,
    running: Mutex<bool>,
}

fn manager() -> &'static Manager {
    static MANAGER: OnceLock<Manager> = OnceLock::new();
    MANAGER.get_or_init(|| Manager {
        watches: Mutex::new(HashMap::new()),
        wake: Condvar::new(),
        running: Mutex::new(false),
    })
}

static NEXT_WATCH: AtomicU64 = AtomicU64::new(1);

/// Starts watching. The first snapshot is taken before this returns, so every
/// change made afterwards is reported. `owner` groups watches for [`unwatch_owner`].
pub fn watch(owner: u64, scanner: Box<dyn Scanner>) -> Result<u64, WatchError> {
    let manager = manager();
    if manager.watches.lock().len() >= MAX_WATCHES {
        return Err(WatchError::TooManyWatches);
    }
    let started = Instant::now();
    let first = scanner.scan().map_err(WatchError::Scan)?;
    let interval = MIN_INTERVAL.max(started.elapsed() * 10);
    let watch = Arc::new(Watch {
        owner,
        scanner,
        state: Mutex::new(WatchState {
            last: first,
            queue: VecDeque::new(),
            overflowed: false,
            interval,
            due: Instant::now() + interval,
            idle_scans: 0,
            stopped: false,
        }),
    });
    let id = NEXT_WATCH.fetch_add(1, Ordering::Relaxed);
    {
        let mut watches = manager.watches.lock();
        if watches.len() >= MAX_WATCHES {
            return Err(WatchError::TooManyWatches);
        }
        watches.insert(id, watch);
    }
    ensure_thread(manager);
    manager.wake.notify_all();
    Ok(id)
}

pub fn unwatch(owner: u64, id: u64) {
    let mut watches = manager().watches.lock();
    if watches.get(&id).is_some_and(|watch| watch.owner == owner) {
        watches.remove(&id);
    }
}

pub fn unwatch_owner(owner: u64) {
    manager().watches.lock().retain(|_, watch| watch.owner != owner);
}

/// What [`drain`] returns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Drained {
    pub batches: Vec<Vec<Change>>,
    /// Nothing more will ever arrive (the root disappeared or reading failed).
    pub stopped: bool,
}

/// Takes the queued change batches of a watch, oldest first. `None` when the
/// watch does not exist or belongs to another owner. A stopped watch is
/// removed once its queue is empty.
pub fn drain(owner: u64, id: u64, max_batches: usize) -> Option<Drained> {
    let watch = manager().watches.lock().get(&id).filter(|watch| watch.owner == owner).cloned()?;
    let mut state = watch.state.lock();
    let take = max_batches.min(state.queue.len());
    let mut batches: Vec<Vec<Change>> = state.queue.drain(..take).collect();
    if state.overflowed {
        state.overflowed = false;
        batches.insert(
            0,
            vec![Change {
                kind: ChangeKind::Unknown,
                path: Vec::new(),
                moved_from: None,
                entry_kind: Kind::Directory,
            }],
        );
    }
    let stopped = state.stopped && state.queue.is_empty();
    drop(state);
    if stopped {
        manager().watches.lock().remove(&id);
    }
    Some(Drained { batches, stopped })
}

/// [`drain`] as JSON: `{ "stopped": bool, "batches": [[{ "type", "path", "movedFrom", "kind" }]] }`.
pub fn changes_json(owner: u64, id: u64, max_batches: usize) -> Option<serde_json::Value> {
    let drained = drain(owner, id, max_batches)?;
    let batches: Vec<Vec<serde_json::Value>> = drained
        .batches
        .iter()
        .map(|batch| {
            batch
                .iter()
                .map(|change| {
                    serde_json::json!({
                        "type": change.kind.as_str(),
                        "path": change.path,
                        "movedFrom": change.moved_from,
                        "kind": if change.entry_kind == Kind::Directory { "directory" } else { "file" },
                    })
                })
                .collect()
        })
        .collect();
    Some(serde_json::json!({ "stopped": drained.stopped, "batches": batches }))
}

fn ensure_thread(manager: &'static Manager) {
    let mut running = manager.running.lock();
    if *running {
        return;
    }
    if thread::Builder::new()
        .name("aries-fs-observer".into())
        .spawn(move || run(manager))
        .is_ok()
    {
        *running = true;
    }
}

fn run(manager: &'static Manager) {
    loop {
        let due: Vec<Arc<Watch>> = {
            let watches = manager.watches.lock();
            if watches.is_empty() {
                *manager.running.lock() = false;
                return;
            }
            let now = Instant::now();
            watches
                .values()
                .filter(|watch| {
                    let state = watch.state.lock();
                    !state.stopped && state.due <= now
                })
                .cloned()
                .collect()
        };
        for watch in due {
            rescan(&watch);
        }
        let mut watches = manager.watches.lock();
        if watches.is_empty() {
            *manager.running.lock() = false;
            return;
        }
        let next = watches
            .values()
            .filter_map(|watch| {
                let state = watch.state.lock();
                (!state.stopped).then_some(state.due)
            })
            .min();
        let wait = next.map_or(Duration::from_millis(500), |due| {
            due.saturating_duration_since(Instant::now()).max(Duration::from_millis(20))
        });
        let _ = manager.wake.wait_for(&mut watches, wait);
    }
}

fn rescan(watch: &Watch) {
    let started = Instant::now();
    let result = watch.scanner.scan();
    let elapsed = started.elapsed();
    let mut state = watch.state.lock();
    match result {
        Ok(snapshot) => {
            let changes = diff(&state.last, &snapshot);
            let root_gone = state.last.entries.contains_key(&Vec::new())
                && !snapshot.entries.contains_key(&Vec::new());
            state.last = snapshot;
            if changes.is_empty() {
                state.idle_scans = state.idle_scans.saturating_add(1);
            } else {
                state.idle_scans = 0;
                if state.queue.len() >= MAX_QUEUED_BATCHES {
                    state.queue.pop_front();
                    state.overflowed = true;
                }
                state.queue.push_back(changes);
            }
            if root_gone {
                // Nothing left to watch.
                state.stopped = true;
            }
            let backoff = MIN_INTERVAL + Duration::from_millis(u64::from(state.idle_scans.min(34)) * 50);
            state.interval = backoff.min(MAX_IDLE_INTERVAL).max(elapsed * 10);
        }
        Err(error) => {
            state.queue.push_back(vec![Change {
                kind: ChangeKind::Errored,
                path: Vec::new(),
                moved_from: None,
                entry_kind: Kind::Directory,
            }]);
            let _ = error;
            state.stopped = true;
        }
    }
    state.due = Instant::now() + state.interval;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    fn file(identity: u64, version: u64) -> Entry {
        Entry { kind: Kind::File, identity: Some(identity), version, size: version }
    }

    fn snapshot(entries: &[(&[&str], Entry)]) -> Snapshot {
        Snapshot {
            entries: entries.iter().map(|(parts, entry)| (path(parts), entry.clone())).collect(),
            truncated: false,
        }
    }

    #[test]
    fn appeared_disappeared_and_modified_are_reported() {
        let old = snapshot(&[(&[], Entry { kind: Kind::Directory, identity: Some(1), version: 0, size: 0 }), (&["a"], file(10, 1)), (&["b"], file(11, 1))]);
        let new = snapshot(&[(&[], Entry { kind: Kind::Directory, identity: Some(1), version: 0, size: 0 }), (&["a"], file(10, 2)), (&["c"], file(12, 1))]);
        let changes = diff(&old, &new);
        let kinds: Vec<_> = changes.iter().map(|change| (change.kind, change.path.clone())).collect();
        assert_eq!(
            kinds,
            vec![
                (ChangeKind::Modified, path(&["a"])),
                (ChangeKind::Disappeared, path(&["b"])),
                (ChangeKind::Appeared, path(&["c"])),
            ]
        );
    }

    #[test]
    fn a_rename_is_a_move_when_the_identity_is_unchanged() {
        let old = snapshot(&[(&["old.txt"], file(7, 1))]);
        let new = snapshot(&[(&["dir", "new.txt"], file(7, 1))]);
        let changes = diff(&old, &new);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, ChangeKind::Moved);
        assert_eq!(changes[0].path, path(&["dir", "new.txt"]));
        assert_eq!(changes[0].moved_from, Some(path(&["old.txt"])));
    }

    #[test]
    fn a_replaced_entry_with_a_new_identity_is_not_a_move() {
        let old = snapshot(&[(&["a"], file(1, 1))]);
        let new = snapshot(&[(&["b"], file(2, 1))]);
        let kinds: Vec<_> = diff(&old, &new).iter().map(|change| change.kind).collect();
        assert_eq!(kinds, vec![ChangeKind::Disappeared, ChangeKind::Appeared]);
    }

    #[test]
    fn a_kind_change_at_one_path_is_a_removal_and_an_appearance() {
        let old = snapshot(&[(&["x"], file(1, 1))]);
        let new = snapshot(&[(&["x"], Entry { kind: Kind::Directory, identity: Some(2), version: 0, size: 0 })]);
        let kinds: Vec<_> = diff(&old, &new).iter().map(|change| change.kind).collect();
        assert_eq!(kinds, vec![ChangeKind::Appeared, ChangeKind::Disappeared]);
    }

    #[test]
    fn truncated_listings_never_claim_removals() {
        let old = snapshot(&[(&["a"], file(1, 1)), (&["b"], file(2, 1))]);
        let mut new = snapshot(&[(&["a"], file(1, 1))]);
        new.truncated = true;
        let changes = diff(&old, &new);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, ChangeKind::Unknown);
    }

    #[test]
    fn disk_scanner_sees_files_and_directories_and_respects_recursion() {
        let root = std::env::temp_dir().join(format!("aries-fs-observer-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"x").unwrap();

        let deep = DiskScanner::new(&root, true).scan().unwrap();
        assert!(deep.entries.contains_key(&path(&["sub", "b.txt"])));
        assert_eq!(deep.entries[&path(&["a.txt"])].size, 5);
        let shallow = DiskScanner::new(&root, false).scan().unwrap();
        assert!(shallow.entries.contains_key(&path(&["sub"])));
        assert!(!shallow.entries.contains_key(&path(&["sub", "b.txt"])));

        std::fs::rename(root.join("a.txt"), root.join("sub").join("moved.txt")).unwrap();
        let after = DiskScanner::new(&root, true).scan().unwrap();
        let changes = diff(&deep, &after);
        #[cfg(unix)]
        assert!(changes.iter().any(|change| change.kind == ChangeKind::Moved
            && change.moved_from == Some(path(&["a.txt"]))));
        assert!(!changes.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_root_is_an_empty_snapshot() {
        let scanner = DiskScanner::new("/definitely/not/here/aries", true);
        assert!(scanner.scan().unwrap().entries.is_empty());
    }

    struct Fixed(Mutex<Vec<Snapshot>>);
    impl Scanner for Fixed {
        fn scan(&self) -> Result<Snapshot, ScanError> {
            let mut list = self.0.lock();
            Ok(if list.len() > 1 { list.remove(0) } else { list[0].clone() })
        }
    }

    #[test]
    fn a_watch_reports_changes_found_by_the_background_scan() {
        let before = snapshot(&[(&["a"], file(1, 1))]);
        let after = snapshot(&[(&["a"], file(1, 2))]);
        let id = watch(9_001, Box::new(Fixed(Mutex::new(vec![before, after])))).unwrap();
        let mut found = Vec::new();
        for _ in 0..40 {
            thread::sleep(Duration::from_millis(100));
            if let Some(drained) = drain(9_001, id, 8) {
                found.extend(drained.batches.into_iter().flatten());
            }
            if !found.is_empty() {
                break;
            }
        }
        unwatch_owner(9_001);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, ChangeKind::Modified);
        assert!(drain(9_001, id, 1).is_none());
        assert!(drain(1, id, 1).is_none());
    }
}
