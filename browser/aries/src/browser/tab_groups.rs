//! State behind pinned tabs, essentials, tab groups, spaces and the saved
//! session (W11). The model follows the upstream UI's tab sidebar (essentials, pinned
//! tabs, spaces) with Chrome-style tab groups (name, color, collapse).
//!
//! `TabOrg` is the per-window part. Spaces and essentials belong to the
//! profile and are shared by every window, so they live in a process-wide
//! store saved to `tab-organisation.json`. The open tabs of all windows are
//! written to `session.json` so the next run can offer to restore them.
//!
//! Tab order is the order of `BrowserWindow::tabs`: pinned tabs come first, a
//! group's tabs sit next to each other. Everything here only keeps the extra
//! facts; `browser/library.rs` reorders the tab list.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

use gpui::{Entity, Subscription};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedReceiver;

use super::TabId;
use crate::{
    address::Address,
    page_commands::library::{self, Link, WindowRequest},
    settings,
};

/// Group colors, the same eight Chrome offers. 0xRRGGBB.
pub(super) const GROUP_COLORS: [u32; 8] = [
    0x5b8def, 0xe5534b, 0xf0b429, 0x3fb950, 0xa371f7, 0xf778ba, 0x39c5cf, 0x9aa0a6,
];
pub(super) const GROUP_COLOR_NAMES: [&str; 8] = [
    "Blue", "Red", "Yellow", "Green", "Purple", "Pink", "Cyan", "Grey",
];

/// The space every tab starts in. It cannot be deleted.
pub(super) const DEFAULT_SPACE: u32 = 0;

/// Least time between two writes of `session.json`.
const SAVE_EVERY: Duration = Duration::from_millis(1500);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Group {
    pub id: u32,
    pub name: String,
    /// Index into [`GROUP_COLORS`].
    pub color: u8,
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Space {
    pub id: u32,
    pub name: String,
    pub hue: u16,
    pub icon: Option<String>,
}

/// A site kept at the start of the strip in every space (the upstream UI essentials).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Essential {
    /// Host without `www.`.
    pub site: String,
    pub url: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedGroup {
    pub name: String,
    pub color: u8,
    pub collapsed: bool,
}

/// One tab of the saved session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub group: Option<SavedGroup>,
    pub space: u32,
}

// --- profile (shared by all windows) ---------------------------------------

#[derive(Serialize, Deserialize)]
pub(super) struct Profile {
    pub spaces: Vec<Space>,
    pub essentials: Vec<Essential>,
    pub next_space: u32,
    /// Bookmark bar visibility; the bar still hides itself while empty.
    #[serde(default = "yes")]
    pub bar: bool,
    /// Open the previous session's tabs again when Aries starts.
    #[serde(default)]
    pub restore: bool,
}

fn yes() -> bool {
    true
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            spaces: Vec::new(),
            essentials: Vec::new(),
            next_space: 1,
            bar: true,
            restore: false,
        }
    }
}

fn profile_path() -> PathBuf {
    settings::config_dir().join("tab-organisation.json")
}

fn session_path() -> PathBuf {
    settings::config_dir().join("session.json")
}

fn previous_path() -> PathBuf {
    settings::config_dir().join("session-previous.json")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn profile_store() -> &'static Mutex<Profile> {
    static PROFILE: OnceLock<Mutex<Profile>> = OnceLock::new();
    PROFILE.get_or_init(|| {
        let mut profile: Profile = fs::read(profile_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if profile.next_space == 0 {
            profile.next_space = profile.spaces.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        }
        Mutex::new(profile)
    })
}

/// Reads or changes the shared profile; changes are written to disk.
pub(super) fn with_profile<R>(change: impl FnOnce(&mut Profile) -> R) -> R {
    let mut profile = lock(profile_store());
    let result = change(&mut profile);
    if let Ok(bytes) = serde_json::to_vec_pretty(&*profile) {
        let path = profile_path();
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(path, bytes);
    }
    result
}

/// Reads the shared profile without writing.
pub(super) fn read_profile<R>(read: impl FnOnce(&Profile) -> R) -> R {
    read(&lock(profile_store()))
}

/// The site key of an address: the host without a leading `www.`.
pub(super) fn site_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    Some(host.strip_prefix("www.").unwrap_or(host).to_owned())
}

// --- session file ----------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
struct SessionFile {
    tabs: Vec<SavedTab>,
}

static LIVE: Mutex<BTreeMap<u64, Vec<SavedTab>>> = Mutex::new(BTreeMap::new());

/// What the previous run left open, once per process. A restore dismisses it.
fn previous_session() -> Vec<SavedTab> {
    static TAKEN: OnceLock<Mutex<Option<Vec<SavedTab>>>> = OnceLock::new();
    let cell = TAKEN.get_or_init(|| {
        let read = |path: PathBuf| -> Vec<SavedTab> {
            fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<SessionFile>(&bytes).ok())
                .map(|file| file.tabs)
                .unwrap_or_default()
        };
        let mut tabs = read(session_path());
        if tabs.is_empty() {
            tabs = read(previous_path());
        } else if let Ok(bytes) = serde_json::to_vec(&SessionFile { tabs: tabs.clone() }) {
            // Keep it until it is restored or dismissed: the new run is about
            // to overwrite session.json.
            let _ = fs::write(previous_path(), bytes);
        }
        Mutex::new(Some(tabs))
    });
    lock(cell).take().unwrap_or_default()
}

/// Forgets the saved previous session (restored or dismissed).
pub(super) fn dismiss_previous() {
    let _ = fs::remove_file(previous_path());
}

fn write_session(serial: u64, tabs: Vec<SavedTab>) {
    let all: Vec<SavedTab> = {
        let mut live = lock(&LIVE);
        live.insert(serial, tabs);
        live.values().flatten().cloned().collect()
    };
    if let Ok(bytes) = serde_json::to_vec(&SessionFile { tabs: all }) {
        let path = session_path();
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(path, bytes);
    }
}

// --- per-window state ------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditTarget {
    Group(u32),
    Space(u32),
    NewSpace,
}

/// The small text field used to name a group or a space.
pub(super) struct Edit {
    pub target: EditTarget,
    pub input: Entity<Address>,
    pub _subscription: Subscription,
}

/// The star popover: the page's bookmark with a name field.
pub(super) struct Star {
    pub url: String,
    /// Id of the bookmark that exists for the page.
    pub bookmark: i64,
    pub input: Entity<Address>,
    pub _subscription: Subscription,
}

/// Which overlay sheet is open in the strip.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Sheet {
    None,
    Closed,
    Spaces,
    /// Menu of a group chip at a window position.
    Group(u32, gpui::Point<gpui::Pixels>),
    /// The folder dropdown of a bookmark bar item.
    BarFolder(i64, gpui::Point<gpui::Pixels>),
    /// Menu of an essential (index into the profile's list).
    Essential(usize, gpui::Point<gpui::Pixels>),
}

pub(super) struct TabOrg {
    /// Identifies this window to the other windows and the page commands.
    pub serial: u64,
    /// Requests for this window; taken once by the hook that drains them.
    pub requests: Option<UnboundedReceiver<WindowRequest>>,
    pub pinned: HashSet<TabId>,
    pub groups: Vec<Group>,
    pub tab_group: HashMap<TabId, u32>,
    /// Space of each tab. A tab seen for the first time joins the active
    /// space, so tabs opened by pages and shortcuts need no hook.
    pub tab_space: RefCell<HashMap<TabId, u32>>,
    pub space: u32,
    pub muted: HashSet<TabId>,
    pub next_group: u32,
    pub sheet: Sheet,
    pub edit: Option<Edit>,
    pub star: Option<Star>,
    /// Tabs the previous run left open, offered once.
    pub previous: Vec<SavedTab>,
    /// Bookmark bar items and the folder dropdown's items (loaded lazily).
    pub bar: RefCell<Vec<Link>>,
    pub bar_loaded: Cell<bool>,
    pub folder_items: RefCell<Vec<Link>>,
    /// Bookmark of the page in front: (address it was looked up for, found).
    pub starred: RefCell<(String, Option<i64>)>,
    last_saved: RefCell<Vec<SavedTab>>,
    last_write: Cell<Option<Instant>>,
}

impl TabOrg {
    pub fn new() -> Self {
        let (serial, requests) = library::register_window();
        Self {
            serial,
            requests: Some(requests),
            pinned: HashSet::new(),
            groups: Vec::new(),
            tab_group: HashMap::new(),
            tab_space: RefCell::new(HashMap::new()),
            space: DEFAULT_SPACE,
            muted: HashSet::new(),
            next_group: 1,
            sheet: Sheet::None,
            edit: None,
            star: None,
            previous: previous_session(),
            bar: RefCell::new(Vec::new()),
            bar_loaded: Cell::new(false),
            folder_items: RefCell::new(Vec::new()),
            starred: RefCell::new((String::new(), None)),
            last_saved: RefCell::new(Vec::new()),
            last_write: Cell::new(None),
        }
    }

    pub fn space_of(&self, id: TabId) -> u32 {
        *self.tab_space.borrow_mut().entry(id).or_insert(self.space)
    }

    pub fn group_of(&self, id: TabId) -> Option<&Group> {
        let group = self.tab_group.get(&id)?;
        self.groups.iter().find(|g| g.id == *group)
    }

    pub fn group_mut(&mut self, id: u32) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == id)
    }

    pub fn is_pinned(&self, id: TabId) -> bool {
        self.pinned.contains(&id)
    }

    /// Drops groups nobody belongs to any more.
    pub fn prune(&mut self, live: &[TabId]) {
        self.pinned.retain(|id| live.contains(id));
        self.muted.retain(|id| live.contains(id));
        self.tab_group.retain(|id, _| live.contains(id));
        self.tab_space.get_mut().retain(|id, _| live.contains(id));
        let used: HashSet<u32> = self.tab_group.values().copied().collect();
        self.groups.retain(|g| used.contains(&g.id));
    }

    /// Writes the session when it changed and the last write is old enough.
    /// Cheap enough to call while drawing: it compares a short list.
    pub fn save_if_due(&self, tabs: Vec<SavedTab>) {
        if *self.last_saved.borrow() == tabs {
            return;
        }
        if self.last_write.get().is_some_and(|at| at.elapsed() < SAVE_EVERY) {
            return;
        }
        self.last_write.set(Some(Instant::now()));
        *self.last_saved.borrow_mut() = tabs.clone();
        write_session(self.serial, tabs);
    }

    /// Writes the session now (window closing).
    pub fn flush(&self, tabs: Vec<SavedTab>) {
        *self.last_saved.borrow_mut() = tabs.clone();
        write_session(self.serial, tabs);
    }
}

impl Drop for TabOrg {
    fn drop(&mut self) {
        library::unregister_window(self.serial);
    }
}
