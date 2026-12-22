//! On-disk V8 code cache.
//!
//! Compiled script data (bytecode) is stored per script so a repeat visit does
//! not parse and compile the same JavaScript again. The cache is keyed by the
//! script URL, a hash of the full source text and the V8 build (version string
//! plus `CachedDataVersionTag`, which folds in the V8 flags).
//!
//! Layout: `<base>/v8-<version>-<tag>/<key>.bin`. Changing the V8 version or
//! flags selects a new directory; old `v8-*` directories are deleted by the
//! pruner. Every file starts with a header that is checked before V8 sees the
//! bytes (magic, tag, kind, source length and hash, payload length and hash).
//! Any mismatch deletes the file and counts as a miss. V8 runs its own
//! sanity check on top and reports `rejected()` for stale data.
//!
//! Admission: the first time a script is seen only a 56 byte marker is written.
//! The second time the script is compiled normally and its cache is produced
//! after it ran, so the cache also holds the functions that the page used. From
//! the third load on the cache is consumed. Scripts of 256 KiB or more (large
//! libraries) skip the marker: their cache is produced on the first run and
//! consumed from the second visit. Bootstrap scripts (static text that
//! the engine embeds) skip the marker step and are compiled eagerly once.
//!
//! All disk writes happen on one background thread. The page thread only reads
//! one file on a lookup and serializes the cache after a run.
//!
//! Limits: total size (default 128 MiB, `ARIES_V8_CODE_CACHE_MB`), 16 MiB per
//! entry, scripts under 1 KiB are not cached (except bootstrap scripts).
//! `ARIES_V8_CODE_CACHE=0` disables the cache. Private browsing must call
//! [`set_enabled`] with `false` so visited URLs are not written to disk.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::OnceLock;

use parking_lot::Mutex;
use std::time::{Duration, SystemTime};

const MAGIC: &[u8; 8] = b"ARIESCC1";
const HEADER_LEN: usize = 56;
const DEFAULT_MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MIN_SOURCE_BYTES: usize = 1024;
/// Scripts at least this large skip the marker visit (see `first_sighting`).
const LARGE_BUNDLE_BYTES: usize = 256 * 1024;
/// Prune down to this share of the limit so the next write does not prune again.
const PRUNE_TARGET_PERCENT: u64 = 75;
/// Run the pruner after this many data writes.
const PRUNE_EVERY_WRITES: u64 = 64;
/// Refresh the file time on a hit only if it is older than this (least recently used order).
const TOUCH_AFTER: Duration = Duration::from_secs(60 * 60);
const STALE_TEMP_AGE: Duration = Duration::from_secs(60 * 60);

/// What kind of script a cache entry is for. Part of the key, so a classic
/// script and a module with the same text never share bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptKind {
    Classic,
    Module,
    /// Static engine scripts (bootstrap shims).
    Bootstrap,
}

impl ScriptKind {
    fn code(self) -> u8 {
        match self {
            Self::Classic => 1,
            Self::Module => 2,
            Self::Bootstrap => 3,
        }
    }
}

/// Settings the browser can apply once at startup, before the first script runs.
#[derive(Clone, Debug, Default)]
pub struct CodeCacheConfig {
    /// Base folder. Must be inside a folder the sandbox lets the process write
    /// (the browser cache folder). `None` keeps the default.
    pub base_dir: Option<PathBuf>,
    /// Total size limit in bytes. `None` keeps the default.
    pub max_total_bytes: Option<u64>,
}

struct Settings {
    base_dir: Option<PathBuf>,
    max_total_bytes: u64,
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(true);
static CONFIG_REQUEST: Mutex<Option<CodeCacheConfig>> = Mutex::new(None);

/// Apply the configuration. Only the first call before the first lookup counts.
pub fn configure(config: CodeCacheConfig) {
    if SETTINGS.get().is_none() {
        *CONFIG_REQUEST.lock() = Some(config);
    }
}

/// Turn the cache on or off at run time (for example for private windows).
/// While it is off nothing is read or written.
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

fn env_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| {
        matches!(
            std::env::var("ARIES_V8_CODE_CACHE").as_deref(),
            Ok("0") | Ok("false") | Ok("off")
        )
    })
}

fn settings() -> &'static Settings {
    SETTINGS.get_or_init(|| {
        let request = CONFIG_REQUEST
            .lock()
            .take()
            .unwrap_or_default();
        let env_dir = std::env::var_os("ARIES_V8_CODE_CACHE_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let env_mb = std::env::var("ARIES_V8_CODE_CACHE_MB")
            .ok()
            .and_then(|value| value.parse::<u64>().ok());
        let base_dir = env_dir
            .or(request.base_dir)
            .or_else(|| default_cache_base().map(|dir| dir.join("v8-code-cache")));
        let max_total_bytes = env_mb
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .or(request.max_total_bytes)
            .unwrap_or(DEFAULT_MAX_TOTAL_BYTES);
        Settings {
            base_dir,
            max_total_bytes,
        }
    })
}

/// Same place as `settings::cache_dir()` in the browser (`<user cache>/aries`),
/// which the sandbox policy opens for writing.
fn default_cache_base() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let root = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Caches"));
    #[cfg(windows)]
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(any(target_os = "macos", windows)))]
    let root = std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
    root.map(|root| root.join("aries"))
}

/// Directory for the running V8 build, created on first use.
fn build_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        if env_disabled() {
            return None;
        }
        let base = settings().base_dir.as_ref()?;
        let version: String = v8::V8::get_version()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let name = format!(
            "v8-{}-{:08x}-p{}",
            version,
            v8::script_compiler::cached_data_version_tag(),
            std::mem::size_of::<usize>() * 8
        );
        let dir = base.join(name);
        fs::create_dir_all(&dir).ok()?;
        Some(dir)
    })
    .as_ref()
}

fn active_dir() -> Option<&'static PathBuf> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    build_dir()
}

// ---------------------------------------------------------------------------
// Hashing. Integrity only (not security): two 64-bit lanes with different
// seeds, 8 bytes per step.
// ---------------------------------------------------------------------------

pub(crate) fn hash128(parts: &[&[u8]]) -> (u64, u64) {
    const M1: u64 = 0x9E37_79B9_7F4A_7C15;
    const M2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    let mut a: u64 = 0x243F_6A88_85A3_08D3;
    let mut b: u64 = 0x1319_8A2E_0370_7344;
    let mut total: u64 = 0;
    for part in parts {
        let mut chunks = part.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes(chunk.try_into().unwrap());
            a = (a ^ word).wrapping_mul(M1).rotate_left(29);
            b = (b.rotate_left(17) ^ word).wrapping_mul(M2).rotate_left(31);
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut buf = [0u8; 8];
            buf[..rest.len()].copy_from_slice(rest);
            let word = u64::from_le_bytes(buf);
            a = (a ^ word).wrapping_mul(M1).rotate_left(29);
            b = (b.rotate_left(17) ^ word).wrapping_mul(M2).rotate_left(31);
        }
        total = total.wrapping_add(part.len() as u64);
        // Part separator so ("ab","c") and ("a","bc") differ.
        a = (a ^ 0xFF ^ total).wrapping_mul(M2).rotate_left(23);
        b = (b ^ 0xA5).wrapping_mul(M1).rotate_left(11);
    }
    a ^= a >> 32;
    b ^= b >> 29;
    (
        a.wrapping_mul(M1) ^ total,
        b.wrapping_mul(M2) ^ total.rotate_left(7),
    )
}

// ---------------------------------------------------------------------------
// File format
// ---------------------------------------------------------------------------

const STATE_MARKER: u8 = 0;
const STATE_DATA: u8 = 1;

#[derive(Clone, Copy)]
struct Key {
    kind: ScriptKind,
    source_len: u64,
    source_hash: (u64, u64),
    file_hash: (u64, u64),
}

impl Key {
    fn new(url: &str, source: &str, kind: ScriptKind) -> Self {
        let source_hash = hash128(&[source.as_bytes()]);
        let tag = v8::script_compiler::cached_data_version_tag().to_le_bytes();
        let file_hash = hash128(&[
            &tag,
            &[kind.code()],
            url.as_bytes(),
            &source_hash.0.to_le_bytes(),
            &source_hash.1.to_le_bytes(),
            &(source.len() as u64).to_le_bytes(),
        ]);
        Self {
            kind,
            source_len: source.len() as u64,
            source_hash,
            file_hash,
        }
    }

    fn file_name(&self) -> String {
        format!("{:016x}{:016x}.bin", self.file_hash.0, self.file_hash.1)
    }
}

fn encode(key: &Key, state: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&v8::script_compiler::cached_data_version_tag().to_le_bytes());
    out.push(key.kind.code());
    out.push(state);
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&key.source_len.to_le_bytes());
    out.extend_from_slice(&key.source_hash.0.to_le_bytes());
    out.extend_from_slice(&key.source_hash.1.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&hash128(&[payload]).0.to_le_bytes());
    out.extend_from_slice(payload);
    debug_assert_eq!(out.len(), HEADER_LEN + payload.len());
    out
}

enum Decoded {
    Marker,
    Data(Vec<u8>),
}

fn decode(key: &Key, bytes: Vec<u8>) -> Option<Decoded> {
    if bytes.len() < HEADER_LEN || &bytes[..8] != MAGIC {
        return None;
    }
    let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    if u32_at(8) != v8::script_compiler::cached_data_version_tag()
        || bytes[12] != key.kind.code()
        || u64_at(16) != key.source_len
        || u64_at(24) != key.source_hash.0
        || u64_at(32) != key.source_hash.1
    {
        return None;
    }
    let payload_len = usize::try_from(u64_at(40)).ok()?;
    if payload_len > MAX_ENTRY_BYTES || bytes.len() != HEADER_LEN + payload_len {
        return None;
    }
    match bytes[13] {
        STATE_MARKER if payload_len == 0 => Some(Decoded::Marker),
        STATE_DATA if payload_len > 0 => {
            let payload = &bytes[HEADER_LEN..];
            if hash128(&[payload]).0 != u64_at(48) {
                return None;
            }
            let mut bytes = bytes;
            bytes.drain(..HEADER_LEN);
            Some(Decoded::Data(bytes))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Background writer and pruner
// ---------------------------------------------------------------------------

enum Job {
    Write { path: PathBuf, bytes: Vec<u8>, data: bool },
}

fn writer() -> Option<&'static Sender<Job>> {
    static WRITER: OnceLock<Option<Sender<Job>>> = OnceLock::new();
    WRITER
        .get_or_init(|| {
            let (tx, rx) = channel::<Job>();
            let spawned = std::thread::Builder::new()
                .name("aries-v8-code-cache".into())
                .spawn(move || {
                    let mut data_writes = 0u64;
                    // One pass at startup removes old V8 builds and stale temp files.
                    prune();
                    while let Ok(Job::Write { path, bytes, data }) = rx.recv() {
                        if write_atomic(&path, &bytes).is_ok() && data {
                            data_writes += 1;
                            if data_writes % PRUNE_EVERY_WRITES == 0 {
                                prune();
                            }
                        }
                    }
                });
            spawned.ok().map(|_| tx)
        })
        .as_ref()
}

fn submit(path: PathBuf, bytes: Vec<u8>, data: bool) {
    if let Some(sender) = writer() {
        let _ = sender.send(Job::Write { path, bytes, data });
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no parent"))?;
    let temp = dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.flush()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Delete other V8 builds' folders, stale temp files, then the oldest entries
/// until the total is under the target.
fn prune() {
    let (Some(current), Some(base)) = (build_dir(), settings().base_dir.as_ref()) else {
        return;
    };
    if let Ok(entries) = fs::read_dir(base) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if path != *current && name.starts_with("v8-") && path.is_dir() {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    let now = SystemTime::now();
    if let Ok(entries) = fs::read_dir(current) {
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let path = entry.path();
            let is_temp = entry.file_name().to_string_lossy().starts_with(".tmp-");
            if is_temp {
                if now.duration_since(modified).unwrap_or_default() > STALE_TEMP_AGE {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            total += meta.len();
            files.push((modified, meta.len(), path));
        }
    }
    let limit = settings().max_total_bytes;
    if total <= limit {
        return;
    }
    let target = limit / 100 * PRUNE_TARGET_PERCENT;
    files.sort_by_key(|(modified, _, _)| *modified);
    for (_, len, path) in files {
        if total <= target {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

// ---------------------------------------------------------------------------
// Lookup
// ---------------------------------------------------------------------------

/// Result of looking a script up before compiling it.
pub enum Lookup {
    /// Cached bytes the compiler should try to consume.
    Hit(Vec<u8>),
    /// Compile normally, then call [`Pending::store`] after the script ran.
    Produce(Pending),
    /// Compile normally; nothing to store (first sighting or not eligible).
    Skip,
}

/// A cache write that is waiting for the script to be compiled or run.
pub struct Pending {
    key: Key,
    path: PathBuf,
}

impl Pending {
    /// Hand over the serialized cache. Writing happens on the background thread.
    pub fn store(self, cache: &[u8]) {
        if cache.is_empty() || cache.len() > MAX_ENTRY_BYTES {
            return;
        }
        submit(self.path, encode(&self.key, STATE_DATA, cache), true);
    }
}

/// Look up `source` (loaded from `url`) before compiling it.
///
/// `url` is the script URL; use a stable name such as `aries-bootstrap:<name>`
/// for engine scripts. Returns `Skip` when the cache is off, the folder is not
/// usable or the script is too small to be worth caching.
pub fn lookup(url: &str, source: &str, kind: ScriptKind) -> Lookup {
    let Some(dir) = active_dir() else {
        return Lookup::Skip;
    };
    if kind != ScriptKind::Bootstrap && source.len() < MIN_SOURCE_BYTES {
        return Lookup::Skip;
    }
    if source.len() > MAX_ENTRY_BYTES * 8 {
        return Lookup::Skip;
    }
    let key = Key::new(url, source, kind);
    let path = dir.join(key.file_name());
    match fs::read(&path) {
        Ok(bytes) => match decode(&key, bytes) {
            Some(Decoded::Data(payload)) => {
                touch_if_old(&path);
                Lookup::Hit(payload)
            }
            Some(Decoded::Marker) => Lookup::Produce(Pending { key, path }),
            None => {
                let _ = fs::remove_file(&path);
                first_sighting(&key, path, kind, source.len())
            }
        },
        Err(_) => first_sighting(&key, path, kind, source.len()),
    }
}

fn first_sighting(key: &Key, path: PathBuf, kind: ScriptKind, source_len: usize) -> Lookup {
    // Large libraries (three.js, Babylon.js, GSAP bundles, frameworks) cost
    // the most to parse and are the most likely to be seen again, so the
    // cache is produced on the first run instead of after a marker visit.
    if kind == ScriptKind::Bootstrap || source_len >= LARGE_BUNDLE_BYTES {
        return Lookup::Produce(Pending { key: *key, path });
    }
    submit(path, encode(key, STATE_MARKER, &[]), false);
    Lookup::Skip
}

/// V8 refused cached bytes (stale or corrupt): remove them so the next
/// compile produces fresh data.
pub fn reject(url: &str, source: &str, kind: ScriptKind) {
    if let Some(dir) = active_dir() {
        let key = Key::new(url, source, kind);
        let _ = fs::remove_file(dir.join(key.file_name()));
    }
}

/// Re-arm production after V8 rejected the bytes.
pub fn pending_after_reject(url: &str, source: &str, kind: ScriptKind) -> Option<Pending> {
    let dir = active_dir()?;
    let key = Key::new(url, source, kind);
    Some(Pending {
        path: dir.join(key.file_name()),
        key,
    })
}

fn touch_if_old(path: &Path) {
    let Ok(meta) = fs::metadata(path) else { return };
    let age = meta
        .modified()
        .ok()
        .and_then(|time| SystemTime::now().duration_since(time).ok())
        .unwrap_or_default();
    if age > TOUCH_AFTER
        && let Ok(file) = fs::OpenOptions::new().write(true).open(path)
    {
        let _ = file.set_modified(SystemTime::now());
    }
}

// ---------------------------------------------------------------------------
// V8 compile helpers
// ---------------------------------------------------------------------------

/// Result of [`compile_classic`].
pub struct CompiledClassic<'s> {
    pub script: Option<v8::Local<'s, v8::Script>>,
    /// Call [`CompiledClassic::store_after_run`] once the script finished running.
    pub pending: Option<Pending>,
}

impl CompiledClassic<'_> {
    /// Serialize the compiled script (now including the functions it ran) and
    /// queue it for writing. Does nothing when no cache is wanted.
    pub fn store_after_run(
        self,
        scope: &v8::PinScope<'_, '_>,
    ) {
        let (Some(script), Some(pending)) = (self.script, self.pending) else {
            return;
        };
        if let Some(cache) = script.get_unbound_script(scope).create_code_cache() {
            pending.store(&cache);
        }
    }
}

/// Compile a classic script, consuming cached bytes when present.
///
/// `source_text` must be the text `source` was created from. `cache_url` is
/// the script URL (`None` skips the cache, for example for `eval`-like strings).
/// Behaves like `v8::Script::compile` otherwise: `script` is `None` on a syntax
/// error and the exception is on the caller's `TryCatch`.
pub fn compile_classic<'s>(
    scope: &v8::PinScope<'s, '_>,
    source: v8::Local<v8::String>,
    source_text: &str,
    origin: Option<&v8::ScriptOrigin>,
    cache_url: Option<&str>,
) -> CompiledClassic<'s> {
    let Some(url) = cache_url else {
        return CompiledClassic {
            script: v8::Script::compile(scope, source, origin),
            pending: None,
        };
    };
    if let Some(origin) = origin
        && let Some(prepared) =
            crate::background_compile::take_classic(scope, url, source_text)
    {
        return compile_prepared_classic(scope, source, source_text, origin, url, prepared);
    }
    match lookup(url, source_text, ScriptKind::Classic) {
        Lookup::Skip => CompiledClassic {
            script: v8::Script::compile(scope, source, origin),
            pending: None,
        },
        Lookup::Produce(pending) => CompiledClassic {
            script: v8::Script::compile(scope, source, origin),
            pending: Some(pending),
        },
        Lookup::Hit(bytes) => {
            let data = v8::script_compiler::CachedData::new(&bytes);
            let mut compiler_source =
                v8::script_compiler::Source::new_with_cached_data(source, origin, data);
            let script = v8::script_compiler::compile(
                scope,
                &mut compiler_source,
                v8::script_compiler::CompileOptions::ConsumeCodeCache,
                v8::script_compiler::NoCacheReason::NoReason,
            );
            let rejected = compiler_source
                .get_cached_data()
                .is_some_and(|data| data.rejected());
            let pending = if rejected {
                reject(url, source_text, ScriptKind::Classic);
                pending_after_reject(url, source_text, ScriptKind::Classic)
            } else {
                None
            };
            CompiledClassic { script, pending }
        }
    }
}

/// Finish work that [`crate::background_compile::prepare_classic`] started.
fn compile_prepared_classic<'s>(
    scope: &v8::PinScope<'s, '_>,
    source: v8::Local<v8::String>,
    source_text: &str,
    origin: &v8::ScriptOrigin,
    url: &str,
    prepared: crate::background_compile::Prepared,
) -> CompiledClassic<'s> {
    use crate::background_compile::Prepared;
    use v8::script_compiler::{CompileOptions, NoCacheReason};
    match prepared {
        Prepared::Streamed(mut streamed) => {
            let script =
                v8::script_streaming::compile_streamed(scope, &mut streamed, source, origin);
            // The cache admission rules still apply to streamed scripts.
            let pending = match lookup(url, source_text, ScriptKind::Classic) {
                Lookup::Produce(pending) => Some(pending),
                Lookup::Hit(_) | Lookup::Skip => None,
            };
            CompiledClassic { script, pending }
        }
        Prepared::Consume { task, bytes } => {
            let Some(mut compiler_source) =
                v8::script_compiler::Source::new_with_consume_task(source, origin, &bytes, task)
            else {
                return CompiledClassic {
                    script: v8::Script::compile(scope, source, Some(origin)),
                    pending: None,
                };
            };
            let script = v8::script_compiler::compile(
                scope,
                &mut compiler_source,
                CompileOptions::ConsumeCodeCache,
                NoCacheReason::NoReason,
            );
            let rejected = compiler_source
                .get_cached_data()
                .is_some_and(|data| data.rejected());
            let pending = if rejected {
                reject(url, source_text, ScriptKind::Classic);
                pending_after_reject(url, source_text, ScriptKind::Classic)
            } else {
                touch_cache_entry(url, source_text, ScriptKind::Classic);
                None
            };
            CompiledClassic { script, pending }
        }
    }
}

/// Hash of the full source text, as used in cache keys.
pub(crate) fn source_hash(source: &str) -> (u64, u64) {
    hash128(&[source.as_bytes()])
}

/// Incremental form of `hash128(&[bytes])` for text that arrives in chunks.
/// `finish` returns exactly what `source_hash` returns for the joined text.
pub(crate) struct StreamingSourceHash {
    a: u64,
    b: u64,
    total: u64,
    carry: [u8; 8],
    carry_len: usize,
}

impl StreamingSourceHash {
    const M1: u64 = 0x9E37_79B9_7F4A_7C15;
    const M2: u64 = 0xC2B2_AE3D_27D4_EB4F;

    pub(crate) fn new() -> Self {
        Self {
            a: 0x243F_6A88_85A3_08D3,
            b: 0x1319_8A2E_0370_7344,
            total: 0,
            carry: [0; 8],
            carry_len: 0,
        }
    }

    fn word(&mut self, word: u64) {
        self.a = (self.a ^ word).wrapping_mul(Self::M1).rotate_left(29);
        self.b = (self.b.rotate_left(17) ^ word)
            .wrapping_mul(Self::M2)
            .rotate_left(31);
    }

    pub(crate) fn update(&mut self, mut bytes: &[u8]) {
        self.total = self.total.wrapping_add(bytes.len() as u64);
        if self.carry_len > 0 {
            let take = (8 - self.carry_len).min(bytes.len());
            self.carry[self.carry_len..self.carry_len + take].copy_from_slice(&bytes[..take]);
            self.carry_len += take;
            bytes = &bytes[take..];
            if self.carry_len < 8 {
                return;
            }
            let word = u64::from_le_bytes(self.carry);
            self.word(word);
            self.carry_len = 0;
        }
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.word(u64::from_le_bytes(chunk.try_into().unwrap()));
        }
        let rest = chunks.remainder();
        self.carry[..rest.len()].copy_from_slice(rest);
        self.carry_len = rest.len();
    }

    pub(crate) fn finish(mut self) -> (u64, u64) {
        if self.carry_len > 0 {
            let mut buf = [0u8; 8];
            buf[..self.carry_len].copy_from_slice(&self.carry[..self.carry_len]);
            self.word(u64::from_le_bytes(buf));
        }
        let total = self.total;
        let mut a = (self.a ^ 0xFF ^ total).wrapping_mul(Self::M2).rotate_left(23);
        let mut b = (self.b ^ 0xA5).wrapping_mul(Self::M1).rotate_left(11);
        a ^= a >> 32;
        b ^= b >> 29;
        (
            a.wrapping_mul(Self::M1) ^ total,
            b.wrapping_mul(Self::M2) ^ total.rotate_left(7),
        )
    }
}

#[cfg(test)]
mod streaming_hash_tests {
    use super::*;

    #[test]
    fn chunked_hash_matches_whole_text_hash() {
        let text = "function f(){return 42}\n// ünïcode ✓ ".repeat(37);
        for split in [1usize, 3, 7, 8, 9, 64, 1000] {
            let mut hasher = StreamingSourceHash::new();
            for chunk in text.as_bytes().chunks(split) {
                hasher.update(chunk);
            }
            assert_eq!(hasher.finish(), source_hash(&text), "split={split}");
        }
        assert_eq!(StreamingSourceHash::new().finish(), source_hash(""));
    }
}

/// Read cached bytes without any side effect (no marker write). Used to start
/// an off-thread deserialization before the script runs.
pub(crate) fn peek_data(url: &str, source: &str, kind: ScriptKind) -> Option<Vec<u8>> {
    let dir = active_dir()?;
    if kind != ScriptKind::Bootstrap && source.len() < MIN_SOURCE_BYTES {
        return None;
    }
    let key = Key::new(url, source, kind);
    let bytes = fs::read(dir.join(key.file_name())).ok()?;
    match decode(&key, bytes)? {
        Decoded::Data(payload) => Some(payload),
        Decoded::Marker => None,
    }
}

fn touch_cache_entry(url: &str, source: &str, kind: ScriptKind) {
    if let Some(dir) = active_dir() {
        touch_if_old(&dir.join(Key::new(url, source, kind).file_name()));
    }
}

/// Compile a module, consuming cached bytes when present. On a miss for a
/// script seen before, the cache is produced right after compile (module
/// evaluation is driven elsewhere, so the cache holds the top level only).
pub fn compile_module_cached<'s>(
    scope: &v8::PinScope<'s, '_>,
    source: v8::Local<v8::String>,
    source_text: &str,
    origin: &v8::ScriptOrigin,
    cache_url: &str,
) -> Option<v8::Local<'s, v8::Module>> {
    use v8::script_compiler::{CachedData, CompileOptions, NoCacheReason, Source, compile_module2};
    // Parsed off the page thread while downloading or after the fetch.
    if let Some(mut streamed) = crate::background_compile::take_module(scope, cache_url, source_text)
        && let Some(module) =
            v8::script_streaming::compile_module_streamed(scope, &mut streamed, source, origin)
    {
        if let Lookup::Produce(pending) = lookup(cache_url, source_text, ScriptKind::Module)
            && let Some(cache) = module.get_unbound_module_script(scope).create_code_cache()
        {
            pending.store(&cache);
        }
        return Some(module);
    }
    let mut produce = None;
    // The cached bytes must outlive `compiler_source`, which keeps a pointer to them.
    let mut hit: Option<Vec<u8>> = None;
    match lookup(cache_url, source_text, ScriptKind::Module) {
        Lookup::Skip => {}
        Lookup::Produce(pending) => produce = Some(pending),
        Lookup::Hit(bytes) => hit = Some(bytes),
    }
    let mut options = CompileOptions::NoCompileOptions;
    let mut compiler_source = match hit.as_deref() {
        Some(bytes) => {
            options = CompileOptions::ConsumeCodeCache;
            Source::new_with_cached_data(source, Some(origin), CachedData::new(bytes))
        }
        None => Source::new(source, Some(origin)),
    };
    let module = compile_module2(scope, &mut compiler_source, options, NoCacheReason::NoReason)?;
    if options == CompileOptions::ConsumeCodeCache
        && compiler_source
            .get_cached_data()
            .is_some_and(|data| data.rejected())
    {
        reject(cache_url, source_text, ScriptKind::Module);
        produce = pending_after_reject(cache_url, source_text, ScriptKind::Module);
    }
    if let Some(pending) = produce
        && let Some(cache) = module.get_unbound_module_script(scope).create_code_cache()
    {
        pending.store(&cache);
    }
    Some(module)
}

/// Bootstrap bytes produced in this process. A second context (iframe, worker,
/// next page) reuses them even while the disk write is queued or the disk cache
/// is switched off. The set is small: only the engine's own scripts.
static BOOTSTRAP_MEMORY: Mutex<Vec<((u64, u64), std::sync::Arc<Vec<u8>>)>> = Mutex::new(Vec::new());

fn bootstrap_memory_get(key: &Key) -> Option<std::sync::Arc<Vec<u8>>> {
    let memory = BOOTSTRAP_MEMORY.lock();
    memory
        .iter()
        .find(|(hash, _)| *hash == key.file_hash)
        .map(|(_, bytes)| bytes.clone())
}

fn bootstrap_memory_put(key: &Key, bytes: &[u8]) {
    let mut memory = BOOTSTRAP_MEMORY.lock();
    if memory.len() < 256 && !memory.iter().any(|(hash, _)| *hash == key.file_hash) {
        memory.push((key.file_hash, std::sync::Arc::new(bytes.to_vec())));
    }
}

/// Compile one of the engine's own scripts. A miss compiles with every
/// function eager (once per V8 build) and stores the result, so later page
/// loads and new contexts skip parsing and compiling the bootstrap text.
pub fn compile_bootstrap<'s>(
    scope: &v8::PinScope<'s, '_>,
    name: &str,
    source_text: &str,
) -> Option<v8::Local<'s, v8::Script>> {
    use v8::script_compiler::{CachedData, CompileOptions, NoCacheReason, Source};
    let source = v8::String::new(scope, source_text)?;
    if env_disabled() {
        return v8::Script::compile(scope, source, None);
    }
    let url = format!("aries-bootstrap:{name}");
    let key = Key::new(&url, source_text, ScriptKind::Bootstrap);
    let mut produce: Option<Pending> = None;
    let mut cached: Option<std::sync::Arc<Vec<u8>>> = bootstrap_memory_get(&key);
    if cached.is_none() {
        match lookup(&url, source_text, ScriptKind::Bootstrap) {
            Lookup::Hit(bytes) => {
                bootstrap_memory_put(&key, &bytes);
                cached = Some(std::sync::Arc::new(bytes));
            }
            Lookup::Produce(pending) => produce = Some(pending),
            Lookup::Skip => {}
        }
    }
    if let Some(bytes) = cached {
        let data = CachedData::new(&bytes);
        let mut compiler_source = Source::new_with_cached_data(source, None, data);
        let script = v8::script_compiler::compile(
            scope,
            &mut compiler_source,
            CompileOptions::ConsumeCodeCache,
            NoCacheReason::NoReason,
        );
        let rejected = compiler_source
            .get_cached_data()
            .is_some_and(|data| data.rejected());
        if !rejected {
            return script;
        }
        // Stale bytes: drop them everywhere and rebuild below.
        reject(&url, source_text, ScriptKind::Bootstrap);
        BOOTSTRAP_MEMORY
            .lock()
            .retain(|(hash, _)| *hash != key.file_hash);
        produce = pending_after_reject(&url, source_text, ScriptKind::Bootstrap);
    }
    let mut compiler_source = Source::new(source, None);
    let unbound = v8::script_compiler::compile_unbound_script(
        scope,
        &mut compiler_source,
        CompileOptions::EagerCompile,
        NoCacheReason::NoReason,
    )?;
    if let Some(cache) = unbound.create_code_cache() {
        bootstrap_memory_put(&key, &cache);
        if let Some(pending) = produce {
            pending.store(&cache);
        }
    }
    Some(unbound.bind_to_current_context(scope))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_separates_parts_and_lengths() {
        assert_ne!(hash128(&[b"ab", b"c"]), hash128(&[b"a", b"bc"]));
        assert_ne!(hash128(&[b"abcdefgh"]), hash128(&[b"abcdefgh\0"]));
        assert_eq!(hash128(&[b"same"]), hash128(&[b"same"]));
    }
}
