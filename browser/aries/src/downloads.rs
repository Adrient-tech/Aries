use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    pin::Pin,
    rc::Rc,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Poll, Waker},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use aries_core::{
    download::{
        DownloadBody, content_length_from_headers, download_request, filename_from_headers,
        filename_from_url, sanitize_filename,
    },
    network::ResourceRequestClient,
    page::RendererPendingDownloadActivation,
};
use aries_fetch::FetchCancelHandle;
use serde::{Deserialize, Serialize};
use tempfile::TempPath;
use tokio::{
    io::AsyncWrite,
    sync::{mpsc, watch},
    task::JoinHandle,
};
use url::Url;

#[derive(Clone, Serialize, Deserialize)]
pub struct Download {
    #[serde(skip)]
    pub id: u64,
    pub name: String,
    pub source: String,
    pub received: u64,
    pub total: Option<u64>,
    pub state: DownloadState,
    /// Receiving is stopped by the person; resumes where it stopped.
    #[serde(default)]
    pub paused: bool,
    /// Start time, seconds since the Unix epoch.
    #[serde(default)]
    pub created: u64,
    /// The file came over a connection that is not encrypted.
    #[serde(default)]
    pub insecure: bool,
    /// Changes every time the entry changes; pages use it to skip old copies.
    #[serde(skip)]
    pub revision: u64,
}

static REVISION: AtomicU64 = AtomicU64::new(1);

fn next_revision() -> u64 {
    REVISION.fetch_add(1, Ordering::Relaxed)
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone, Serialize, Deserialize)]
pub enum DownloadState {
    Downloading,
    Complete(PathBuf),
    /// Finished, but kept apart in the hold folder until the person keeps or
    /// discards it, because its type can run code (see [`held_type`]).
    Held(PathBuf),
    Canceled,
    Failed(String),
}

impl Download {
    pub fn is_active(&self) -> bool {
        matches!(self.state, DownloadState::Downloading)
    }
}

#[derive(Clone, Copy)]
pub enum DownloadCommand {
    Cancel(u64),
    Remove(u64),
    Clear,
    /// Stops receiving (the connection stays open) until `Resume`.
    Pause(u64),
    Resume(u64),
    /// Moves a held file into the download folder.
    Keep(u64),
    /// Deletes a held file.
    Discard(u64),
}

#[derive(Clone)]
pub struct DownloadClient {
    pub commands: mpsc::UnboundedSender<DownloadCommand>,
    pub entries: watch::Receiver<Vec<Download>>,
    pub directory: PathBuf,
}

static CLIENT: OnceLock<DownloadClient> = OnceLock::new();

/// The running download client, for the page commands (`download_call`).
pub fn client() -> Option<&'static DownloadClient> {
    CLIENT.get()
}

impl DownloadClient {
    pub fn channel(
        directory: PathBuf,
    ) -> (
        Self,
        mpsc::UnboundedReceiver<DownloadCommand>,
        watch::Sender<Vec<Download>>,
    ) {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (entries, updates) = watch::channel(Vec::new());
        let client = Self {
            commands,
            entries: updates,
            directory,
        };
        let _ = CLIENT.set(client.clone());
        (client, receiver, entries)
    }

    pub fn send(&self, command: DownloadCommand) {
        let _ = self.commands.send(command);
    }
}

pub struct Downloads {
    entries: watch::Sender<Vec<Download>>,
    directory: PathBuf,
    history: RefCell<Option<DownloadHistory>>,
    next_id: Cell<u64>,
    active: RefCell<HashMap<u64, FetchCancelHandle>>,
    /// Pause switches of the downloads in flight.
    gates: RefCell<HashMap<u64, Arc<PauseGate>>>,
    stopping: Cell<bool>,
    /// The engine's network client. `None` while the browser has no engine of
    /// its own (renderer-per-site mode); `set_loader` supplies it when the
    /// in-process fallback starts one later.
    loader: RefCell<Option<ResourceRequestClient>>,
    /// Downloads that run inside a renderer process, by (owner, id in that
    /// process). The renderer sends progress; pause, resume and cancel go back
    /// through `control`.
    remote: RefCell<HashMap<(u64, u64), RemoteDownload>>,
}

/// What the person asked for on a download that runs in a renderer process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteAction {
    Pause,
    Resume,
    Cancel,
}

/// How a renderer's download ended without a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteEnd {
    Canceled,
    Failed(String),
}

/// A progress report from a renderer process.
#[derive(Clone, Debug, Default)]
pub struct RemoteProgress {
    pub name: String,
    pub source: String,
    pub received: u64,
    /// 0 when the size is unknown.
    pub total: u64,
    pub paused: bool,
    pub insecure: bool,
}

struct RemoteDownload {
    id: u64,
    control: Rc<dyn Fn(RemoteAction)>,
}

/// Lets the person stop a transfer without closing it. The file writer
/// refuses to make progress while `paused` is set, so the body stops being
/// read and the connection applies back pressure to the server.
#[derive(Default)]
struct PauseGate {
    paused: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl PauseGate {
    fn set(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if !paused
            && let Some(waker) = lock(&self.waker).take()
        {
            waker.wake();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The download file, wrapped so a pause holds back every write.
struct PausableFile {
    inner: tokio::fs::File,
    gate: Arc<PauseGate>,
}

impl AsyncWrite for PausableFile {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.gate.paused.load(Ordering::Acquire) {
            *lock(&self.gate.waker) = Some(cx.waker().clone());
            // Look again: a resume between the check and the store would
            // otherwise leave this task asleep.
            if self.gate.paused.load(Ordering::Acquire) {
                return Poll::Pending;
            }
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// File types that can run code when opened. They finish into a hold folder
/// and wait for the person to keep or discard them (the "danger check").
pub fn held_type(name: &str) -> bool {
    const RISKY: [&str; 24] = [
        "exe", "msi", "bat", "cmd", "com", "scr", "ps1", "vbs", "vbe", "wsf", "jar", "reg", "dll",
        "sh", "run", "bin", "appimage", "desktop", "deb", "rpm", "apk", "dmg", "pkg", "lnk",
    ];
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| RISKY.iter().any(|risky| extension.eq_ignore_ascii_case(risky)))
}

const HOLD_FOLDER: &str = ".aries-held";

/// Opens a file or folder with the desktop's default program.
pub fn open_path(path: &Path) -> io::Result<()> {
    std::process::Command::new("xdg-open")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

/// Shows a file in its folder (opens the folder; most Linux file managers
/// cannot be told to select a file portably).
pub fn reveal_path(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) if parent.is_dir() => open_path(parent),
        _ => Err(io::Error::new(io::ErrorKind::NotFound, "folder is gone")),
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Preferences {
    /// Asking where to save needs a dialog Aries does not draw yet; the
    /// switch is kept so the Settings page can show it.
    #[serde(default)]
    pub ask_destination: bool,
    /// Folder chosen with the system picker; `None` is the Downloads folder.
    #[serde(default)]
    pub directory: Option<PathBuf>,
}

fn preferences_path() -> PathBuf {
    crate::settings::config_dir().join("downloads.json")
}

pub fn preferences() -> Preferences {
    fs::read_to_string(preferences_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_preferences(preferences: &Preferences) -> io::Result<()> {
    let path = preferences_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec(preferences)?)
}

/// Where new downloads go: the folder chosen in Settings when it still
/// exists, else the default.
fn effective_directory(default: &Path) -> PathBuf {
    preferences()
        .directory
        .filter(|directory| directory.is_dir())
        .unwrap_or_else(|| default.to_path_buf())
}

/// Asks the desktop for a folder (zenity or kdialog). `Ok(None)` when the
/// person cancels; `Err` when no picker is installed.
pub fn choose_directory() -> io::Result<Option<PathBuf>> {
    let attempts: [(&str, &[&str]); 2] = [
        ("zenity", &["--file-selection", "--directory", "--title=Choose download folder"]),
        ("kdialog", &["--getexistingdirectory", "--title", "Choose download folder"]),
    ];
    for (program, arguments) in attempts {
        match std::process::Command::new(program).args(arguments).output() {
            Ok(output) if output.status.success() => {
                let chosen = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                return Ok((!chosen.is_empty()).then(|| PathBuf::from(chosen)));
            }
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::Unsupported, "no folder picker is installed"))
}

/// Ids removed lately, so a page that polls `updates` learns of them.
static REMOVED: Mutex<VecDeque<u64>> = Mutex::new(VecDeque::new());

pub fn recently_removed() -> Vec<u64> {
    lock(&REMOVED).iter().copied().collect()
}

fn note_removed(id: u64) {
    let mut removed = lock(&REMOVED);
    removed.push_back(id);
    while removed.len() > 256 {
        removed.pop_front();
    }
}

/// Tells the open pages the list changed, at most a few times a second.
async fn announce_changes(mut entries: watch::Receiver<Vec<Download>>) {
    while entries.changed().await.is_ok() {
        if let Some(pages) = crate::internal_pages::global() {
            pages.emit("aries:downloads-changed", serde_json::json!({ "profile": "default" }));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

struct DownloadHistory {
    updates: watch::Sender<()>,
    writer: JoinHandle<()>,
}

impl Downloads {
    pub fn new(
        loader: Option<ResourceRequestClient>,
        entries: watch::Sender<Vec<Download>>,
        directory: PathBuf,
        profile: Option<&Path>,
    ) -> Rc<Self> {
        let history = profile.map(|profile| profile.join("download-history.json"));
        // Without a profile folder the list comes from the downloads table of
        // the profile database (aries-stores), which also keeps every later download.
        let (mut restored, mut mirrored): (Vec<Download>, HashMap<u64, i64>) = match history.as_deref() {
            Some(path) => (load_history(path), HashMap::new()),
            None => {
                let records = restore_from_store();
                let mut map = HashMap::new();
                let list = records
                    .into_iter()
                    .map(|(store_id, entry)| {
                        map.insert(store_id as u64, store_id);
                        entry
                    })
                    .collect();
                (list, map)
            }
        };
        restored.retain(|entry| !entry.is_active());
        let mut renumbered = HashMap::new();
        for (id, entry) in restored.iter_mut().enumerate() {
            if let Some(store_id) = mirrored.get(&entry.id) {
                renumbered.insert(id as u64, *store_id);
            }
            entry.id = id as u64;
            entry.revision = next_revision();
        }
        if history.is_none() {
            mirrored = renumbered;
        }
        let next_id = restored.len() as u64;
        entries.send_replace(restored);
        tokio::spawn(announce_changes(entries.subscribe()));
        tokio::spawn(mirror_to_store(entries.subscribe(), mirrored));
        let history = history.map(|path| {
            let (updates, changes) = watch::channel(());
            DownloadHistory {
                updates,
                writer: tokio::spawn(write_history_updates(path, entries.subscribe(), changes)),
            }
        });
        Rc::new(Self {
            entries,
            directory,
            history: RefCell::new(history),
            next_id: Cell::new(next_id),
            active: RefCell::new(HashMap::new()),
            gates: RefCell::new(HashMap::new()),
            stopping: Cell::new(false),
            loader: RefCell::new(loader),
            remote: RefCell::new(HashMap::new()),
        })
    }

    pub fn start(self: &Rc<Self>, activation: RendererPendingDownloadActivation) {
        if self.stopping.get() {
            return;
        }
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let url = Url::parse(&activation.url).ok();
        let name = activation
            .suggested_filename
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .map(sanitize_filename)
            .or_else(|| url.as_ref().and_then(filename_from_url))
            .unwrap_or_else(|| "download".to_owned());
        let source = url.as_ref().map(download_source).unwrap_or_default();
        let cancel = FetchCancelHandle::new();
        self.active.borrow_mut().insert(id, cancel.clone());
        let gate = Arc::new(PauseGate::default());
        self.gates.borrow_mut().insert(id, Arc::clone(&gate));
        let insecure = url.as_ref().is_some_and(|url| url.scheme() == "http");
        self.entries.send_modify(|entries| {
            entries.insert(
                0,
                Download {
                    id,
                    name,
                    source,
                    received: 0,
                    total: None,
                    state: DownloadState::Downloading,
                    paused: false,
                    created: now_unix(),
                    insecure,
                    revision: next_revision(),
                },
            )
        });
        let downloads = Rc::clone(self);
        tokio::task::spawn_local(async move {
            let result = downloads.transfer(id, activation, &cancel, gate).await;
            let canceled = cancel.is_cancelled();
            downloads.active.borrow_mut().remove(&id);
            downloads.gates.borrow_mut().remove(&id);
            downloads.update(id, |entry| {
                entry.paused = false;
                entry.state = match result {
                    Ok((path, bytes, held)) => {
                        entry.name = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        entry.received = bytes;
                        entry.total = Some(bytes);
                        if held {
                            DownloadState::Held(path)
                        } else {
                            DownloadState::Complete(path)
                        }
                    }
                    Err(_) if canceled => DownloadState::Canceled,
                    Err(error) => DownloadState::Failed(format!("{error:#}")),
                };
            });
            downloads.persist();
        });
    }

    /// W20: takes in a download that a renderer process finished into its
    /// staging folder. The renderer is untrusted, so the path must be a plain
    /// file inside `staging_root`; the file then moves into the download
    /// folder (or the hold folder for risky types) like any other download.
    pub fn adopt_finished(&self, staging_root: &Path, path: &Path, name: &str, source: &str) {
        self.adopt(None, staging_root, path, name, source);
    }

    /// Like [`Self::adopt_finished`] for a download whose progress was shown
    /// (see [`Self::remote_progress`]): the list entry is completed in place.
    pub fn adopt_finished_remote(
        &self,
        owner: u64,
        remote_id: u64,
        staging_root: &Path,
        path: &Path,
        name: &str,
        source: &str,
    ) {
        let reuse = self.remote.borrow_mut().remove(&(owner, remote_id)).map(|entry| entry.id);
        self.adopt(reuse, staging_root, path, name, source);
    }

    /// Shows or updates a download that runs in a renderer process.
    /// `control` carries the person's pause, resume and cancel back to it.
    pub fn remote_progress(
        &self,
        owner: u64,
        remote_id: u64,
        progress: RemoteProgress,
        control: Rc<dyn Fn(RemoteAction)>,
    ) {
        if self.stopping.get() {
            return;
        }
        let known = self.remote.borrow().get(&(owner, remote_id)).map(|entry| entry.id);
        let total = (progress.total > 0).then_some(progress.total);
        if let Some(id) = known {
            self.update(id, |entry| {
                if entry.is_active() {
                    entry.received = progress.received;
                    entry.total = total;
                    entry.paused = progress.paused;
                    if !progress.name.is_empty() {
                        entry.name = sanitize_filename(&progress.name);
                    }
                }
            });
            return;
        }
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        self.remote
            .borrow_mut()
            .insert((owner, remote_id), RemoteDownload { id, control });
        let name = if progress.name.trim().is_empty() {
            "download".to_owned()
        } else {
            sanitize_filename(&progress.name)
        };
        self.entries.send_modify(|entries| {
            entries.insert(
                0,
                Download {
                    id,
                    name,
                    source: progress.source.chars().take(256).collect(),
                    received: progress.received,
                    total,
                    state: DownloadState::Downloading,
                    paused: progress.paused,
                    created: now_unix(),
                    insecure: progress.insecure,
                    revision: next_revision(),
                },
            )
        });
    }

    /// A renderer's download ended without a file (cancelled or failed).
    pub fn remote_ended(&self, owner: u64, remote_id: u64, end: RemoteEnd) {
        let Some(entry) = self.remote.borrow_mut().remove(&(owner, remote_id)) else {
            return;
        };
        self.update(entry.id, |download| {
            download.paused = false;
            download.state = match end {
                RemoteEnd::Canceled => DownloadState::Canceled,
                RemoteEnd::Failed(message) => DownloadState::Failed(message),
            };
        });
        self.persist();
    }

    /// The renderer process of `owner` ended: its unfinished downloads stop.
    pub fn remote_owner_gone(&self, owner: u64) {
        let gone: Vec<u64> = self
            .remote
            .borrow()
            .keys()
            .filter(|(key, _)| *key == owner)
            .map(|(_, id)| *id)
            .collect();
        for id in gone {
            self.remote_ended(owner, id, RemoteEnd::Failed("The page's process ended".to_owned()));
        }
    }

    /// Supplies the engine's network client for downloads that run in this
    /// process. The host calls it when the in-process engine starts after the
    /// download manager (the fallback when a renderer process cannot start).
    pub fn set_loader(&self, loader: ResourceRequestClient) {
        *self.loader.borrow_mut() = Some(loader);
    }

    fn remote_control(&self, id: u64) -> Option<Rc<dyn Fn(RemoteAction)>> {
        self.remote
            .borrow()
            .values()
            .find(|entry| entry.id == id)
            .map(|entry| Rc::clone(&entry.control))
    }

    fn adopt(&self, reuse: Option<u64>, staging_root: &Path, path: &Path, name: &str, source: &str) {
        let (Ok(real), Ok(root)) = (path.canonicalize(), staging_root.canonicalize()) else {
            return;
        };
        if !real.starts_with(&root) {
            eprintln!("aries: refused a download path outside the staging folder");
            return;
        }
        let size = match fs::symlink_metadata(&real) {
            Ok(metadata) if metadata.is_file() => metadata.len(),
            _ => return,
        };
        let name = sanitize_filename(name);
        let held = held_type(&name);
        let target = if held {
            self.directory.join(HOLD_FOLDER)
        } else {
            self.directory.clone()
        };
        let id = reuse.unwrap_or_else(|| {
            let id = self.next_id.get();
            self.next_id.set(id + 1);
            id
        });
        let state = match fs::create_dir_all(&target)
            .map_err(anyhow::Error::from)
            .and_then(|()| move_noclobber(&real, &target, &name))
        {
            Ok(path) if held => DownloadState::Held(path),
            Ok(path) => DownloadState::Complete(path),
            Err(error) => DownloadState::Failed(format!("{error:#}")),
        };
        let finished = Download {
            id,
            name,
            source: source.chars().take(256).collect(),
            received: size,
            total: Some(size),
            state,
            paused: false,
            created: now_unix(),
            insecure: false,
            revision: next_revision(),
        };
        self.entries.send_modify(|entries| {
            match reuse.and_then(|id| entries.iter_mut().find(|entry| entry.id == id)) {
                // Keep the place and the start time of a download shown before.
                Some(entry) => {
                    let (created, insecure) = (entry.created, entry.insecure);
                    *entry = Download { created, insecure, ..finished };
                }
                None => entries.insert(0, finished),
            }
        });
        self.persist();
    }

    pub async fn shutdown(&self) {
        self.stopping.set(true);
        for cancel in self.active.borrow().values() {
            cancel.cancel();
        }
        // A paused transfer must wake up to see the cancel.
        for gate in self.gates.borrow().values() {
            gate.set(false);
        }
        // Downloads in renderer processes end with their process.
        let remote: Vec<((u64, u64), Rc<dyn Fn(RemoteAction)>)> = self
            .remote
            .borrow()
            .iter()
            .map(|(key, entry)| (*key, Rc::clone(&entry.control)))
            .collect();
        for ((owner, id), control) in remote {
            control(RemoteAction::Cancel);
            self.remote_ended(owner, id, RemoteEnd::Canceled);
        }
        let mut entries = self.entries.subscribe();
        let _ = entries
            .wait_for(|entries| entries.iter().all(|entry| !entry.is_active()))
            .await;
        let history = self.history.borrow_mut().take();
        if let Some(DownloadHistory { updates, writer }) = history {
            drop(updates);
            if let Err(error) = writer.await {
                eprintln!("Could not finish download history writer: {error}");
            }
        }
    }

    pub fn command(&self, command: DownloadCommand) {
        match command {
            DownloadCommand::Cancel(id) => {
                if let Some(control) = self.remote_control(id) {
                    control(RemoteAction::Cancel);
                    return;
                }
                if let Some(cancel) = self.active.borrow().get(&id) {
                    cancel.cancel();
                }
                // A paused transfer must wake up to see the cancel.
                if let Some(gate) = self.gates.borrow().get(&id) {
                    gate.set(false);
                }
                return;
            }
            DownloadCommand::Pause(id) | DownloadCommand::Resume(id) => {
                let pause = matches!(command, DownloadCommand::Pause(_));
                if let Some(control) = self.remote_control(id) {
                    // The renderer confirms with its next progress report;
                    // the list shows the wish at once.
                    control(if pause { RemoteAction::Pause } else { RemoteAction::Resume });
                    self.update(id, |entry| entry.paused = pause);
                    return;
                }
                if let Some(gate) = self.gates.borrow().get(&id) {
                    gate.set(pause);
                    self.update(id, |entry| entry.paused = pause);
                }
                return;
            }
            DownloadCommand::Keep(id) => {
                self.keep(id);
                self.persist();
                return;
            }
            DownloadCommand::Discard(id) => {
                let held = self.held_path(id);
                if let Some(path) = held {
                    let _ = fs::remove_file(path);
                    self.entries
                        .send_modify(|entries| entries.retain(|entry| entry.id != id));
                    note_removed(id);
                    self.persist();
                }
                return;
            }
            DownloadCommand::Remove(_) | DownloadCommand::Clear => {}
        }
        // Held files wait for a decision, so removing them from the list
        // would lose them; they stay until kept or discarded.
        let mut removed = Vec::new();
        self.entries.send_modify(|entries| {
            entries.retain(|entry| {
                let drop_it = !entry.is_active()
                    && !matches!(entry.state, DownloadState::Held(_))
                    && match command {
                        DownloadCommand::Remove(id) => entry.id == id,
                        _ => true,
                    };
                if drop_it {
                    removed.push(entry.id);
                }
                !drop_it
            });
        });
        for id in removed {
            note_removed(id);
        }
        self.persist();
    }

    fn held_path(&self, id: u64) -> Option<PathBuf> {
        self.entries.borrow().iter().find_map(|entry| match &entry.state {
            DownloadState::Held(path) if entry.id == id => Some(path.clone()),
            _ => None,
        })
    }

    /// Moves a held file next to the other downloads.
    fn keep(&self, id: u64) {
        let Some(held) = self.held_path(id) else {
            return;
        };
        let directory = effective_directory(&self.directory);
        let name = held
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_owned());
        let result = fs::create_dir_all(&directory)
            .map_err(anyhow::Error::from)
            .and_then(|()| move_noclobber(&held, &directory, &name));
        self.update(id, |entry| {
            entry.state = match result {
                Ok(path) => DownloadState::Complete(path),
                Err(error) => DownloadState::Failed(format!("{error:#}")),
            };
        });
    }

    async fn transfer(
        &self,
        id: u64,
        activation: RendererPendingDownloadActivation,
        cancel: &FetchCancelHandle,
        gate: Arc<PauseGate>,
    ) -> Result<(PathBuf, u64, bool)> {
        if let Some(error) = activation.desktop_failure {
            anyhow::bail!("{error}");
        }
        let (url, status, headers, body) = if let Some(response) = activation.response {
            (
                Url::parse(&response.final_url)?,
                response.status,
                response.headers,
                response.body.into(),
            )
        } else {
            let initiator = activation.navigation_initiator.as_ref();
            let request = download_request(&activation.url, initiator.map(|source| source.url()))?;
            let request = match initiator {
                Some(source) => request
                    .with_request_origin(source.origin())
                    .with_subresource_request_metadata(source.request_metadata()),
                None => request,
            };
            ensure!(
                matches!(request.url.scheme(), "http" | "https"),
                "Download source is unavailable"
            );
            let transport_cancel = FetchCancelHandle::new();
            let stream = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    transport_cancel.cancel();
                    anyhow::bail!("Download canceled");
                }
                response = async {
                    // W20: in renderer-per-site mode the browser has no engine of
                    // its own; downloads then arrive finished from the renderer.
                    let loader = self
                        .loader
                        .borrow()
                        .clone()
                        .context("downloads run in the page's renderer process")?;
                    loader.fetch_raw_stream_with_cancel(request, transport_cancel.clone()).await
                } => response?,
            };
            (
                stream.final_url.clone(),
                stream.status,
                stream.headers.clone(),
                DownloadBody::Streaming(Box::new(stream)),
            )
        };
        ensure!(
            (200..300).contains(&status),
            "Server returned HTTP {status}"
        );
        let name = filename_from_headers(&headers)
            .or_else(|| {
                activation
                    .suggested_filename
                    .as_deref()
                    .filter(|name| !name.trim().is_empty())
                    .map(sanitize_filename)
            })
            .or_else(|| filename_from_url(&url))
            .unwrap_or_else(|| "download".to_owned());
        let total = body.known_size().or_else(|| {
            (!headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-encoding")))
            .then(|| content_length_from_headers(&headers))
            .flatten()
        });
        self.update(id, |entry| {
            entry.name.clone_from(&name);
            entry.source = download_source(&url);
            entry.total = total;
        });
        let held = held_type(&name);
        let directory = effective_directory(&self.directory);
        let temporary_directory = if held {
            directory.join(HOLD_FOLDER)
        } else {
            directory.clone()
        };
        let temporary = tokio::task::spawn_blocking(move || {
            fs::create_dir_all(&temporary_directory).context("Create the download folder")?;
            tempfile::Builder::new()
                .prefix(".aries-")
                .suffix(".crdownload")
                .tempfile_in(temporary_directory)
                .context("Create the temporary download file")
        })
        .await??;
        let (file, temp_path) = temporary.into_parts();
        let mut writer = PausableFile {
            inner: tokio::fs::File::from_std(file),
            gate,
        };
        let transport_cancel = body.cancellation_handle();
        let received = Cell::new(0);
        let result = {
            let transfer = body.write_to(&mut writer, |bytes| received.set(bytes));
            tokio::pin!(transfer);
            let mut progress = tokio::time::interval(Duration::from_millis(125));
            progress.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut reported = 0;
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => break Err(anyhow::anyhow!("Download canceled")),
                    result = &mut transfer => break result,
                    _ = progress.tick() => {
                        let bytes = received.get();
                        if bytes != reported {
                            self.update(id, |entry| entry.received = bytes);
                            reported = bytes;
                        }
                    }
                }
            }
        };
        if result.is_err() {
            transport_cancel.cancel();
            use tokio::io::AsyncWriteExt as _;
            let _ = writer.flush().await;
            self.update(id, |entry| entry.received = received.get());
        }
        let bytes = result?;
        drop(writer);
        ensure!(!cancel.is_cancelled(), "Download canceled");
        let target = if held {
            directory.join(HOLD_FOLDER)
        } else {
            directory
        };
        let path = tokio::task::spawn_blocking(move || persist_file(temp_path, &target, &name))
            .await??;
        Ok((path, bytes, held))
    }

    fn update(&self, id: u64, change: impl FnOnce(&mut Download)) {
        self.entries.send_if_modified(|entries| {
            let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
                return false;
            };
            change(entry);
            entry.revision = next_revision();
            true
        });
    }

    fn persist(&self) {
        if let Some(history) = self.history.borrow().as_ref() {
            let _ = history.updates.send(());
        }
    }
}

async fn write_history_updates(
    path: PathBuf,
    entries: watch::Receiver<Vec<Download>>,
    mut changes: watch::Receiver<()>,
) {
    while changes.changed().await.is_ok() {
        let history: Vec<_> = entries
            .borrow()
            .iter()
            .filter(|entry| !entry.is_active())
            .cloned()
            .collect();
        let path = path.clone();
        let result = tokio::task::spawn_blocking(move || write_history(&path, &history)).await;
        if let Err(error) = result.map_err(anyhow::Error::from).flatten() {
            eprintln!("Could not save download history: {error:#}");
        }
    }
}

fn download_source(url: &Url) -> String {
    match url.origin().ascii_serialization().as_str() {
        "null" => match url.scheme() {
            "blob" | "data" => "Generated by the page".to_owned(),
            _ => String::new(),
        },
        origin => origin.to_owned(),
    }
}

fn persist_file(mut temp: TempPath, directory: &Path, name: &str) -> Result<PathBuf> {
    let file = Path::new(name);
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    let extension = file
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    for number in 0..100_000u32 {
        let path = if number == 0 {
            directory.join(name)
        } else {
            let suffix = format!(" ({number})");
            let limit = 255usize.saturating_sub(suffix.len() + extension.len());
            let stem = &stem[..stem.floor_char_boundary(limit)];
            directory.join(format!("{stem}{suffix}{extension}"))
        };
        match temp.persist_noclobber(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => temp = error.path,
            Err(error) => return Err(error.error).context("Save the finished download"),
        }
    }
    anyhow::bail!("No free file name for the download in {}", directory.display())
}

/// Moves `source` into `directory` under `name`, adding " (n)" when the name
/// is taken. The name is reserved first so two moves cannot collide.
fn move_noclobber(source: &Path, directory: &Path, name: &str) -> Result<PathBuf> {
    let file = Path::new(name);
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    let extension = file
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    for number in 0..10_000 {
        let path = if number == 0 {
            directory.join(name)
        } else {
            directory.join(format!("{stem} ({number}){extension}"))
        };
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => {
                if fs::rename(source, &path).is_err() {
                    // Another file system (for example the cache folder to the
                    // downloads folder): copy, then remove the original.
                    fs::copy(source, &path).context("Move the kept download")?;
                    let _ = fs::remove_file(source);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("Save the kept download"),
        }
    }
    anyhow::bail!("No free file name")
}

/// Finished downloads of the profile database, newest first, with their row ids.
fn restore_from_store() -> Vec<(i64, Download)> {
    use aries_stores::DownloadState as Stored;
    let Some(stores) = crate::page_commands::storage::stores() else { return Vec::new() };
    let Ok(records) = stores.downloads.list(500) else { return Vec::new() };
    records
        .into_iter()
        .filter(|record| record.state.is_finished())
        .map(|record| {
            let state = match record.state {
                Stored::Completed => DownloadState::Complete(PathBuf::from(&record.path)),
                Stored::Cancelled => DownloadState::Canceled,
                _ => DownloadState::Failed(record.error.clone().unwrap_or_else(|| "Download failed".to_owned())),
            };
            let entry = Download {
                id: record.id as u64,
                name: record.file_name,
                source: record.url,
                received: u64::try_from(record.received_bytes).unwrap_or(0),
                total: record.total_bytes.and_then(|total| u64::try_from(total).ok()),
                state,
                paused: false,
                created: u64::try_from(record.started_at).unwrap_or(0),
                insecure: false,
                revision: 0,
            };
            (record.id, entry)
        })
        .collect()
}

/// Keeps the downloads table of the profile database (aries-stores) in step
/// with the list: new downloads get a row, progress and the end state are
/// written, and removed entries lose their row.
async fn mirror_to_store(mut entries: watch::Receiver<Vec<Download>>, mut rows: HashMap<u64, i64>) {
    use aries_stores::DownloadState as Stored;
    // A private window leaves no download list behind.
    if crate::page_commands::shell::is_private() {
        return;
    }
    let mut written: HashMap<u64, (u64, bool)> = HashMap::new();
    // Entries restored from download-history.json are already finished and
    // were written in an earlier run: they are not added a second time.
    for entry in entries.borrow().iter().filter(|entry| !entry.is_active() && !rows.contains_key(&entry.id)) {
        written.insert(entry.id, (entry.received, true));
    }
    for entry in entries.borrow().iter().filter(|entry| rows.contains_key(&entry.id)) {
        written.insert(entry.id, (entry.received, !entry.is_active()));
    }
    loop {
        let snapshot = entries.borrow_and_update().clone();
        if let Some(stores) = crate::page_commands::storage::stores() {
            let store = &stores.downloads;
            let live: std::collections::HashSet<u64> = snapshot.iter().map(|entry| entry.id).collect();
            for entry in &snapshot {
                let finished = !entry.is_active();
                if written.get(&entry.id) == Some(&(entry.received, finished)) {
                    continue;
                }
                let path = match &entry.state {
                    DownloadState::Complete(path) | DownloadState::Held(path) => path.display().to_string(),
                    _ => String::new(),
                };
                let total = entry.total.and_then(|total| i64::try_from(total).ok());
                let row = match rows.get(&entry.id) {
                    Some(row) => *row,
                    None => match store.start(&entry.source, &path, &entry.name, "", total) {
                        Ok(row) => {
                            rows.insert(entry.id, row);
                            row
                        }
                        Err(_) => continue,
                    },
                };
                let _ = store.progress(row, i64::try_from(entry.received).unwrap_or(i64::MAX), total);
                let (state, error) = match &entry.state {
                    DownloadState::Downloading if entry.paused => (Stored::Paused, None),
                    DownloadState::Downloading => (Stored::InProgress, None),
                    DownloadState::Complete(_) | DownloadState::Held(_) => (Stored::Completed, None),
                    DownloadState::Canceled => (Stored::Cancelled, None),
                    DownloadState::Failed(message) => (Stored::Failed, Some(message.as_str())),
                };
                let _ = store.set_state(row, state, error);
                written.insert(entry.id, (entry.received, finished));
            }
            let gone: Vec<u64> = rows.keys().copied().filter(|id| !live.contains(id)).collect();
            for id in gone {
                if let Some(row) = rows.remove(&id) {
                    let _ = store.remove(row);
                }
                written.remove(&id);
            }
        }
        if entries.changed().await.is_err() {
            return;
        }
        // Progress arrives many times a second; write at most twice a second.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

fn load_history(path: &Path) -> Vec<Download> {
    let result = File::open(path)
        .map_err(anyhow::Error::from)
        .and_then(|file| Ok(serde_json::from_reader(file)?));
    match result {
        Ok(entries) => entries,
        Err(error) => {
            if !error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                eprintln!("Could not load download history: {error:#}");
            }
            Vec::new()
        }
    }
}

fn write_history(path: &Path, entries: &[Download]) -> Result<()> {
    let directory = path
        .parent()
        .context("Download history has no parent folder")?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(temporary.as_file_mut(), entries)?;
    temporary.persist(path)?;
    Ok(())
}
