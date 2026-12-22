//! V8 startup snapshot files: storage, validation and the helper process.
//!
//! A snapshot holds the per-isolate bootstrap state the renderer would
//! otherwise rebuild for every isolate (interface templates, the global
//! templates and one fresh window or worker context). The renderer decides
//! what goes in; this module only stores, checks and loads the result.
//!
//! The snapshot is made in a separate helper process
//! (`<exe> --aries-helper=v8-snapshot <kind> <output>`), because V8 aborts the
//! process when a snapshot references a native address it was not told about.
//! A crash there only means "no snapshot": the browser keeps creating isolates
//! the normal way, and a marker stops retries until the executable changes.
//!
//! Each file is valid for one executable, V8 version, V8 flags and pointer
//! width. It stores the native addresses the snapshot uses as distances from
//! a fixed function in this executable, so the external reference table can
//! be rebuilt after address space randomization. Anything that does not match
//! is deleted and rebuilt.
//!
//! A file reaches `Isolate::New` only after three checks that cannot abort the
//! browser: the file checksum and identity (executable fingerprint, V8
//! version, flags); a hash of the external reference table plus a test that
//! every table address lies inside this executable; and a trial load in a
//! throw-away child process (`ARIES_V8_SNAPSHOT_VERIFY=1`) that records a
//! `.verified` marker on success. Any failure deletes the file and leaves a
//! `.failed` marker, and isolates start without a snapshot.
//!
//! Off unless the embedder calls [`configure_dir`] (the browser does, after it
//! knows its cache folder). `ARIES_V8_SNAPSHOT=0` turns it off.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, UNIX_EPOCH};

use parking_lot::Mutex;

use crate::code_cache::hash128;

const MAGIC: &[u8; 8] = b"ARIESSN1";
const FORMAT_VERSION: u32 = 2;
/// The helper is killed after this long.
const HELPER_TIMEOUT: Duration = Duration::from_secs(120);
/// Snapshot kinds the renderer builds. Unknown kinds are refused.
pub const KIND_PAGE: &str = "page";
pub const KIND_WORKER_DEDICATED: &str = "worker-dedicated";
pub const KIND_WORKER_SHARED: &str = "worker-shared";
pub const KIND_WORKER_SERVICE: &str = "worker-service";
pub const KINDS: [&str; 4] = [
    KIND_PAGE,
    KIND_WORKER_DEDICATED,
    KIND_WORKER_SHARED,
    KIND_WORKER_SERVICE,
];
/// Command-line flag of the helper process.
pub const HELPER_FLAG: &str = "--aries-helper=v8-snapshot";

static DIR: OnceLock<PathBuf> = OnceLock::new();
static BUILD_ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// `false` makes this process load snapshots only and never start the
/// helper (renderer child processes; the browser process builds them).
pub fn set_build_allowed(allowed: bool) {
    BUILD_ALLOWED.store(allowed, std::sync::atomic::Ordering::Relaxed);
}

/// Enable snapshots stored in `dir`. The folder must be writable under the
/// sandbox (the browser cache folder). Only the first call counts. The
/// executable must answer [`HELPER_FLAG`] by calling the renderer's helper
/// entry point.
pub fn configure_dir(dir: PathBuf) {
    let _ = DIR.set(dir);
}

fn disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| {
        // Off by default: loading a snapshot this build cannot read aborts
        // V8 inside Isolate::New, which no fallback can catch. Opt in with
        // ARIES_V8_SNAPSHOT=1 until snapshot loading is proven on real runs.
        !matches!(
            std::env::var("ARIES_V8_SNAPSHOT").as_deref(),
            Ok("1") | Ok("true") | Ok("on")
        )
    })
}

fn kind_name(kind: &str) -> Option<&'static str> {
    KINDS.iter().copied().find(|known| *known == kind)
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

/// Hash of everything a snapshot depends on. Needs V8 to be initialized.
fn identity() -> (u64, u64) {
    static IDENTITY: OnceLock<(u64, u64)> = OnceLock::new();
    *IDENTITY.get_or_init(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        let meta = fs::metadata(&exe).ok();
        let size = meta.as_ref().map(|meta| meta.len()).unwrap_or(0);
        let modified = meta
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| time.as_nanos())
            .unwrap_or(0);
        let fingerprint = executable_fingerprint(&exe);
        let text = format!(
            "{}|{size}|{modified}|{fingerprint:032x}|{}|{:08x}|{}|{}|{FORMAT_VERSION}",
            exe.display(),
            v8::V8::get_version(),
            v8::script_compiler::cached_data_version_tag(),
            crate::effective_flags(),
            std::mem::size_of::<usize>() * 8,
        );
        hash128(&[text.as_bytes()])
    })
}

/// Hash of the first and last 64 KiB of the executable. With its size and
/// modification time this tells two builds apart even if one keeps the path
/// and the clock did not move.
fn executable_fingerprint(exe: &Path) -> u128 {
    use std::io::{Read as _, Seek as _, SeekFrom};
    const WINDOW: usize = 64 * 1024;
    let Ok(mut file) = fs::File::open(exe) else {
        return 0;
    };
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let window = WINDOW.min(length as usize);
    let mut head = vec![0u8; window];
    let mut tail = vec![0u8; window];
    if file.read_exact(&mut head).is_err() {
        head.clear();
    }
    if file.seek(SeekFrom::Start(length.saturating_sub(window as u64))).is_err()
        || file.read_exact(&mut tail).is_err()
    {
        tail.clear();
    }
    let (a, b) = hash128(&[&head, &tail]);
    (u128::from(a) << 64) | u128::from(b)
}

/// Hash of the external reference table (offsets from the anchor).
fn table_hash(offsets: &[i64]) -> [u8; 16] {
    let mut bytes = Vec::with_capacity(offsets.len() * 8);
    for offset in offsets {
        bytes.extend_from_slice(&offset.to_le_bytes());
    }
    let (a, b) = hash128(&[&bytes]);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&a.to_le_bytes());
    out[8..].copy_from_slice(&b.to_le_bytes());
    out
}

fn verified_marker_path(dir: &Path, kind: &str) -> PathBuf {
    dir.join(format!("{kind}.verified"))
}

/// Marker content: identity plus the file's trailing checksum, so a replaced
/// file is never trusted on the strength of an older trial.
fn verified_marker_bytes(file_bytes: &[u8]) -> Vec<u8> {
    let mut out = identity_bytes().to_vec();
    if file_bytes.len() >= 8 {
        out.extend_from_slice(&file_bytes[file_bytes.len() - 8..]);
    }
    out
}

/// Whether every table address lies inside a mapping of this executable.
/// Only checkable on Linux; elsewhere the trial load decides.
fn addresses_in_executable(offsets: &[i64]) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let exe = exe.to_string_lossy().into_owned();
        let Ok(maps) = fs::read_to_string("/proc/self/maps") else {
            return true;
        };
        let ranges: Vec<(usize, usize)> = maps
            .lines()
            .filter(|line| line.trim_end().ends_with(exe.as_str()))
            .filter_map(|line| {
                let range = line.split_whitespace().next()?;
                let (start, end) = range.split_once('-')?;
                Some((
                    usize::from_str_radix(start, 16).ok()?,
                    usize::from_str_radix(end, 16).ok()?,
                ))
            })
            .collect();
        if ranges.is_empty() {
            return true;
        }
        let anchor = v8::external_reference_recorder::anchor_address() as i64;
        offsets.iter().all(|offset| {
            let address = anchor.wrapping_add(*offset) as usize;
            ranges.iter().any(|(start, end)| address >= *start && address < *end)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = offsets;
        true
    }
}

fn file_path(dir: &Path, kind: &str) -> PathBuf {
    dir.join(format!("{kind}.snapshot"))
}

fn failed_marker_path(dir: &Path, kind: &str) -> PathBuf {
    dir.join(format!("{kind}.failed"))
}

fn identity_bytes() -> [u8; 16] {
    let (a, b) = identity();
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&a.to_le_bytes());
    out[8..].copy_from_slice(&b.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// File format
// ---------------------------------------------------------------------------

fn encode(kind: &str, offsets: &[i64], manifest: &[u8], blob: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + offsets.len() * 8 + manifest.len() + blob.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&(kind.len() as u16).to_le_bytes());
    out.extend_from_slice(kind.as_bytes());
    out.extend_from_slice(&identity_bytes());
    out.extend_from_slice(&(offsets.len() as u32).to_le_bytes());
    for offset in offsets {
        out.extend_from_slice(&offset.to_le_bytes());
    }
    out.extend_from_slice(&table_hash(offsets));
    out.extend_from_slice(&(manifest.len() as u32).to_le_bytes());
    out.extend_from_slice(manifest);
    out.extend_from_slice(&(blob.len() as u64).to_le_bytes());
    out.extend_from_slice(blob);
    let checksum = hash128(&[&out]).0;
    out.extend_from_slice(&checksum.to_le_bytes());
    out
}

struct Decoded {
    offsets: Vec<i64>,
    manifest: Vec<u8>,
    blob: Vec<u8>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(count)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
}

fn decode(kind: &str, bytes: &[u8]) -> Option<Decoded> {
    if bytes.len() < 8 + 8 {
        return None;
    }
    let (body, checksum) = bytes.split_at(bytes.len() - 8);
    if hash128(&[body]).0 != u64::from_le_bytes(checksum.try_into().ok()?) {
        return None;
    }
    let mut reader = Reader { bytes: body, at: 0 };
    if reader.take(8)? != MAGIC || reader.u32()? != FORMAT_VERSION {
        return None;
    }
    let kind_len = reader.u16()? as usize;
    if reader.take(kind_len)? != kind.as_bytes() {
        return None;
    }
    if reader.take(16)? != identity_bytes() {
        return None;
    }
    let count = reader.u32()? as usize;
    if count > 1 << 20 {
        return None;
    }
    let mut offsets = Vec::with_capacity(count);
    for _ in 0..count {
        offsets.push(reader.u64()? as i64);
    }
    if reader.take(16)? != table_hash(&offsets) {
        return None;
    }
    let manifest_len = reader.u32()? as usize;
    let manifest = reader.take(manifest_len)?.to_vec();
    let blob_len = usize::try_from(reader.u64()?).ok()?;
    let blob = reader.take(blob_len)?.to_vec();
    (reader.at == body.len()).then_some(Decoded {
        offsets,
        manifest,
        blob,
    })
}

/// Write a snapshot file. Used by the helper process. `functions` are the
/// absolute native addresses in the order of the external reference table the
/// snapshot was created with.
pub fn write_file(
    out: &Path,
    kind: &str,
    blob: &[u8],
    manifest: &str,
    functions: &[usize],
) -> std::io::Result<()> {
    let anchor = v8::external_reference_recorder::anchor_address() as i64;
    let offsets: Vec<i64> = functions
        .iter()
        .map(|address| (*address as i64).wrapping_sub(anchor))
        .collect();
    let bytes = encode(kind, &offsets, manifest.as_bytes(), blob);
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = out.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(&bytes)?;
        file.flush()?;
        fs::rename(&temp, out)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// A snapshot loaded for this process. Lives for the rest of the process,
/// because every isolate created from it keeps pointers into the blob and the
/// table.
pub struct LoadedSnapshot {
    pub kind: &'static str,
    pub blob: &'static [u8],
    pub manifest: &'static str,
    pub external_references: &'static [v8::ExternalReference],
}

// SAFETY: the blob and the external reference table are read-only for the
// rest of the process. The references are addresses of functions and statics
// that V8 only reads while deserializing.
unsafe impl Sync for LoadedSnapshot {}

enum KindState {
    Unknown,
    /// The helper finished; load once more, and give up if that fails (the
    /// file does not match this process, for example other V8 flags).
    JustBuilt,
    Loaded(&'static LoadedSnapshot),
    Building,
    Unavailable,
}

fn states() -> &'static Mutex<HashMap<&'static str, KindState>> {
    static STATES: OnceLock<Mutex<HashMap<&'static str, KindState>>> = OnceLock::new();
    STATES.get_or_init(|| Mutex::new(HashMap::new()))
}

enum LoadOutcome {
    Ready(&'static LoadedSnapshot),
    /// The file is structurally fine but no trial load passed for it yet.
    NeedsVerify,
    Missing,
}

fn try_load(dir: &Path, kind: &'static str) -> LoadOutcome {
    let path = file_path(dir, kind);
    let Ok(bytes) = fs::read(&path) else {
        return LoadOutcome::Missing;
    };
    let marker = fs::read(verified_marker_path(dir, kind)).ok();
    if marker.as_deref() != Some(verified_marker_bytes(&bytes).as_slice()) {
        // Not tried by a child process for this exact file: never hand it to
        // Isolate::New here, where a bad blob aborts the whole process.
        return match decode(kind, &bytes) {
            Some(_) => LoadOutcome::NeedsVerify,
            None => {
                let _ = fs::remove_file(&path);
                LoadOutcome::Missing
            }
        };
    }
    match load_bytes(kind, &bytes) {
        Some(snapshot) => LoadOutcome::Ready(snapshot),
        None => {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(verified_marker_path(dir, kind));
            LoadOutcome::Missing
        }
    }
}

/// Load a snapshot file in the verification child process, without the
/// marker and without the opt-in switch. Needs V8 to be initialized.
pub fn load_for_verify(kind: &str, path: &Path) -> Option<&'static LoadedSnapshot> {
    let kind = kind_name(kind)?;
    let bytes = fs::read(path).ok()?;
    load_bytes(kind, &bytes)
}

fn load_bytes(kind: &'static str, bytes: &[u8]) -> Option<&'static LoadedSnapshot> {
    let decoded = decode(kind, bytes)?;
    if !addresses_in_executable(&decoded.offsets) {
        return None;
    }
    let manifest = String::from_utf8(decoded.manifest).ok()?;
    let blob: &'static [u8] = Box::leak(decoded.blob.into_boxed_slice());
    if !v8::StartupData::from(blob).is_valid() {
        return None;
    }
    let anchor = v8::external_reference_recorder::anchor_address() as i64;
    let mut table: Vec<v8::ExternalReference> = decoded
        .offsets
        .iter()
        .map(|offset| v8::ExternalReference {
            pointer: anchor.wrapping_add(*offset) as usize as *mut std::ffi::c_void,
        })
        .collect();
    table.push(v8::ExternalReference {
        pointer: std::ptr::null_mut(),
    });
    let snapshot = Box::leak(Box::new(LoadedSnapshot {
        kind,
        blob,
        manifest: Box::leak(manifest.into_boxed_str()),
        external_references: Box::leak(table.into_boxed_slice()),
    }));
    Some(snapshot)
}

/// The snapshot for `kind`, if one is ready. When none exists yet, starts the
/// helper in the background (once per process) and returns `None`; isolates
/// created after it finished get the snapshot. Call after V8 initialization.
pub fn get(kind: &str) -> Option<&'static LoadedSnapshot> {
    if disabled() || std::env::var_os("ARIES_V8_SNAPSHOT_HELPER").is_some() {
        return None;
    }
    let kind = kind_name(kind)?;
    let dir = DIR.get()?;
    let mut states = states().lock();
    let state = states.entry(kind).or_insert(KindState::Unknown);
    match state {
        KindState::Loaded(snapshot) => return Some(*snapshot),
        KindState::Building | KindState::Unavailable => return None,
        KindState::Unknown | KindState::JustBuilt => {}
    }
    let just_built = matches!(state, KindState::JustBuilt);
    match try_load(dir, kind) {
        LoadOutcome::Ready(snapshot) => {
            *state = KindState::Loaded(snapshot);
            return Some(snapshot);
        }
        LoadOutcome::NeedsVerify => {
            if !BUILD_ALLOWED.load(std::sync::atomic::Ordering::Relaxed) {
                // Only the browser process runs trial loads; look again later.
                return None;
            }
            *state = KindState::Building;
            drop(states);
            start_verify(dir.clone(), kind);
            return None;
        }
        LoadOutcome::Missing => {}
    }
    if just_built {
        *state = KindState::Unavailable;
        return None;
    }
    if !BUILD_ALLOWED.load(std::sync::atomic::Ordering::Relaxed) {
        // Look again for the file at the next isolate.
        return None;
    }
    if failed_for_this_build(dir, kind) {
        *state = KindState::Unavailable;
        return None;
    }
    *state = KindState::Building;
    drop(states);
    start_helper(dir.clone(), kind);
    None
}

/// `CreateParams` for an isolate of `kind`: with the snapshot and its
/// external reference table when one is ready, plain defaults otherwise.
pub fn create_params(kind: &str) -> (v8::CreateParams, Option<&'static LoadedSnapshot>) {
    let Some(snapshot) = get(kind) else {
        return (v8::CreateParams::default(), None);
    };
    let params = v8::CreateParams::default()
        .snapshot_blob(v8::StartupData::from(snapshot.blob))
        .external_references(Cow::Borrowed(snapshot.external_references));
    (params, Some(snapshot))
}

/// The renderer found the loaded snapshot unusable (for example its contents
/// do not match this build's interface table). Stop using it in this process
/// and rebuild it on the next start.
pub fn discard(kind: &str) {
    let Some(kind) = kind_name(kind) else { return };
    if let Some(dir) = DIR.get() {
        let _ = fs::remove_file(file_path(dir, kind));
        let _ = fs::remove_file(verified_marker_path(dir, kind));
    }
    states().lock().insert(kind, KindState::Unavailable);
}

fn failed_for_this_build(dir: &Path, kind: &str) -> bool {
    fs::read(failed_marker_path(dir, kind)).is_ok_and(|bytes| bytes == identity_bytes())
}

/// Trial-load an existing file in a child process (no building).
fn start_verify(dir: PathBuf, kind: &'static str) {
    let spawned = std::thread::Builder::new()
        .name(format!("aries-v8-snapshot-verify-{kind}"))
        .spawn(move || {
            let ok = verify_in_child(&dir, kind);
            if !ok {
                let _ = fs::remove_file(file_path(&dir, kind));
                let _ = fs::remove_file(verified_marker_path(&dir, kind));
                let _ = fs::write(failed_marker_path(&dir, kind), identity_bytes());
            }
            states().lock().insert(
                kind,
                if ok {
                    KindState::JustBuilt
                } else {
                    KindState::Unavailable
                },
            );
        });
    if spawned.is_err() {
        states().lock().insert(kind, KindState::Unavailable);
    }
}

/// Run `<exe> --aries-helper=v8-snapshot <kind> <file>` with
/// `ARIES_V8_SNAPSHOT_VERIFY=1`: the child creates an isolate and a context
/// from the file and exits 0. A V8 abort only kills the child. On success the
/// `.verified` marker is written.
fn verify_in_child(dir: &Path, kind: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let path = file_path(dir, kind);
    let Ok(bytes) = fs::read(&path) else {
        return false;
    };
    let Ok(mut child) = Command::new(exe)
        .arg(HELPER_FLAG)
        .arg(kind)
        .arg(&path)
        .env("ARIES_V8_SNAPSHOT_HELPER", "1")
        .env("ARIES_V8_SNAPSHOT_VERIFY", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let started = Instant::now();
    let passed = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() > HELPER_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break false,
        }
    };
    // The file must not have changed while the trial ran.
    if passed && fs::read(&path).is_ok_and(|now| now == bytes) {
        let _ = fs::write(verified_marker_path(dir, kind), verified_marker_bytes(&bytes));
        true
    } else {
        false
    }
}

fn start_helper(dir: PathBuf, kind: &'static str) {
    let spawned = std::thread::Builder::new()
        .name(format!("aries-v8-snapshot-{kind}"))
        .spawn(move || {
            let ok = run_helper(&dir, kind) && verify_in_child(&dir, kind);
            if !ok {
                let _ = fs::remove_file(file_path(&dir, kind));
                let _ = fs::remove_file(verified_marker_path(&dir, kind));
            }
            if !ok {
                let _ = fs::create_dir_all(&dir);
                let _ = fs::write(failed_marker_path(&dir, kind), identity_bytes());
            } else {
                let _ = fs::remove_file(failed_marker_path(&dir, kind));
            }
            // The next isolate of this kind loads the new file (or stays cold).
            states().lock().insert(
                kind,
                if ok {
                    KindState::JustBuilt
                } else {
                    KindState::Unavailable
                },
            );
        });
    if spawned.is_err() {
        states().lock().insert(kind, KindState::Unavailable);
    }
}

fn run_helper(dir: &Path, kind: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let out = file_path(dir, kind);
    let Ok(mut child) = Command::new(exe)
        .arg(HELPER_FLAG)
        .arg(kind)
        .arg(&out)
        .env("ARIES_V8_SNAPSHOT_HELPER", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
    else {
        return false;
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let _ = fs::remove_file(&out);
                    return false;
                }
                // Validate before anyone loads it.
                return fs::read(&out).is_ok_and(|bytes| decode(kind, &bytes).is_some());
            }
            Ok(None) if started.elapsed() > HELPER_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_file(&out);
                return false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return false,
        }
    }
}

/// Parsed form of the manifest the renderer stored with a snapshot:
/// `data <role> <index>` and `context <role> <index>` lines.
#[derive(Debug, Default, Clone)]
pub struct SnapshotManifest {
    pub kind: String,
    pub data: HashMap<String, usize>,
    pub contexts: HashMap<String, usize>,
}

impl SnapshotManifest {
    pub fn parse(text: &str) -> Option<Self> {
        let mut manifest = Self::default();
        for line in text.lines() {
            let mut parts = line.splitn(3, ' ');
            match (parts.next(), parts.next(), parts.next()) {
                (Some("kind"), Some(kind), None) => manifest.kind = kind.to_owned(),
                (Some("data"), Some(role), Some(index)) => {
                    manifest.data.insert(role.to_owned(), index.parse().ok()?);
                }
                (Some("context"), Some(role), Some(index)) => {
                    manifest.contexts.insert(role.to_owned(), index.parse().ok()?);
                }
                (Some(""), None, None) | (None, _, _) => {}
                _ => return None,
            }
        }
        Some(manifest)
    }

    pub fn render(&self) -> String {
        let mut out = format!("kind {}\n", self.kind);
        let mut data: Vec<_> = self.data.iter().collect();
        data.sort();
        for (role, index) in data {
            out.push_str(&format!("data {role} {index}\n"));
        }
        let mut contexts: Vec<_> = self.contexts.iter().collect();
        contexts.sort();
        for (role, index) in contexts {
            out.push_str(&format!("context {role} {index}\n"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_round_trips() {
        let mut manifest = SnapshotManifest {
            kind: "page".into(),
            ..Default::default()
        };
        manifest.data.insert("global".into(), 0);
        manifest.data.insert("iface/3/EventTarget".into(), 2);
        manifest.contexts.insert("window".into(), 0);
        let parsed = SnapshotManifest::parse(&manifest.render()).unwrap();
        assert_eq!(parsed.kind, "page");
        assert_eq!(parsed.data.get("iface/3/EventTarget"), Some(&2));
        assert_eq!(parsed.contexts.get("window"), Some(&0));
    }
}
