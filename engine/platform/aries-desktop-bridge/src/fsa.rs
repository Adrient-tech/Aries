//! Disk access for File System Access handles (`showOpenFilePicker`,
//! `showSaveFilePicker`, `showDirectoryPicker`).
//!
//! A page can only touch paths the user picked in a portal dialog (or children
//! of a picked directory). Every call here checks that against the owner's
//! grant list; there is no way to name another path. Writes go to a swap file
//! next to the target and replace it when the stream closes, as the spec asks.
//! File bytes cross the JSON boundary as base64 in chunks of at most 4 MiB.

use crate::error::{Error, ErrorKind, Result};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::UNIX_EPOCH,
};

pub const MAX_CHUNK: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
struct Grant {
    root: PathBuf,
    write: bool,
}

struct Swap {
    owner: u64,
    target: PathBuf,
    swap: PathBuf,
    file: File,
}

static GRANTS: Mutex<Option<HashMap<u64, Vec<Grant>>>> = Mutex::new(None);
static SWAPS: Mutex<Option<HashMap<u64, Swap>>> = Mutex::new(None);
static NEXT_SWAP: AtomicU64 = AtomicU64::new(1);

/// Resolve a path that may not exist yet: canonicalize the parent, append the name.
fn resolve(path: &Path) -> Result<PathBuf> {
    match path.canonicalize() {
        Ok(real) => Ok(real),
        Err(_) => {
            let parent = path.parent().ok_or_else(|| Error::invalid("path has no parent"))?;
            let name = path.file_name().ok_or_else(|| Error::invalid("path has no name"))?;
            Ok(parent.canonicalize()?.join(name))
        }
    }
}

/// Record that the user picked `path`. Called only with portal results.
pub fn grant(owner: u64, path: &str, write: bool) -> Result<()> {
    let root = resolve(Path::new(path))?;
    GRANTS.lock().get_or_insert_with(HashMap::new).entry(owner).or_default().push(Grant { root, write });
    Ok(())
}

pub fn forget_owner(owner: u64) {
    aries_fs_observer::unwatch_owner(owner);
    if let Some(grants) = GRANTS.lock().as_mut() {
        grants.remove(&owner);
    }
    let mut dropped = Vec::new();
    if let Some(swaps) = SWAPS.lock().as_mut() {
        let tokens: Vec<u64> = swaps.iter().filter(|(_, swap)| swap.owner == owner).map(|(token, _)| *token).collect();
        for token in tokens {
            if let Some(swap) = swaps.remove(&token) {
                dropped.push(swap);
            }
        }
    }
    for swap in dropped {
        let _ = std::fs::remove_file(swap.swap);
    }
}

fn allowed(owner: u64, path: &Path, need_write: bool) -> Result<PathBuf> {
    let real = resolve(path)?;
    let guard = GRANTS.lock();
    let ok = guard
        .as_ref()
        .and_then(|grants| grants.get(&owner))
        .is_some_and(|list| list.iter().any(|grant| real.starts_with(&grant.root) && (grant.write || !need_write)));
    if ok { Ok(real) } else { Err(Error::denied("The page has no access to this path")) }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| Error::invalid(format!("missing {key}")))
}

fn mtime_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/// `{ kind, size, lastModified }`
pub fn stat(owner: u64, args: &Value) -> Result<Value> {
    let path = allowed(owner, Path::new(text(args, "path")?), false)?;
    let meta = std::fs::metadata(&path)?;
    Ok(json!({
        "kind": if meta.is_dir() { "directory" } else { "file" },
        "size": meta.len(),
        "lastModified": mtime_ms(&meta),
    }))
}

/// Starts observing a granted file or directory (`FileSystemObserver.observe`).
/// `args`: path, recursive. Returns `{ id }`; read the changes with [`changes`].
pub fn watch(owner: u64, args: &Value) -> Result<Value> {
    let path = allowed(owner, Path::new(text(args, "path")?), false)?;
    let recursive = args.get("recursive").and_then(Value::as_bool).unwrap_or(false);
    let scanner = aries_fs_observer::DiskScanner::new(path, recursive);
    let id = aries_fs_observer::watch(owner, Box::new(scanner)).map_err(|error| Error::failed(error.to_string()))?;
    Ok(json!({ "id": id }))
}

fn watch_id(args: &Value) -> Result<u64> {
    args.get("id").and_then(Value::as_u64).ok_or_else(|| Error::invalid("missing id"))
}

/// `{ stopped, batches: [[{ type, path, movedFrom, kind }]] }` for an observer started by [`watch`].
pub fn changes(owner: u64, args: &Value) -> Result<Value> {
    let max = args.get("max").and_then(Value::as_u64).unwrap_or(16).clamp(1, 256) as usize;
    aries_fs_observer::changes_json(owner, watch_id(args)?, max).ok_or_else(|| Error::failed("unknown observer"))
}

/// Stops an observer.
pub fn unwatch(owner: u64, args: &Value) -> Result<Value> {
    aries_fs_observer::unwatch(owner, watch_id(args)?);
    Ok(json!({}))
}

/// `{ entries: [{ name, kind }] }`, sorted by name.
pub fn list(owner: u64, args: &Value) -> Result<Value> {
    let path = allowed(owner, Path::new(text(args, "path")?), false)?;
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) { "directory" } else { "file" };
        entries.push(json!({ "name": name, "kind": kind }));
    }
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({ "entries": entries }))
}

/// Resolve (and optionally create) a child. `args`: path (directory), name, kind, create.
pub fn child(owner: u64, args: &Value) -> Result<Value> {
    let dir = text(args, "path")?;
    let name = text(args, "name")?;
    if !valid_name(name) {
        return Err(Error::invalid("invalid name"));
    }
    let want = text(args, "kind")?;
    let create = args.get("create").and_then(Value::as_bool).unwrap_or(false);
    let dir = allowed(owner, Path::new(dir), create)?;
    let full = dir.join(name);
    match std::fs::symlink_metadata(&full) {
        Ok(meta) => {
            let is_dir = std::fs::metadata(&full).map(|m| m.is_dir()).unwrap_or(meta.is_dir());
            if (want == "directory") != is_dir {
                return Err(Error::new(ErrorKind::TypeMismatch, "the entry has the other kind"));
            }
            // A symlink could point outside the grant; re-check the real target.
            allowed(owner, &full, false)?;
        }
        Err(_) if create => {
            if want == "directory" {
                std::fs::create_dir(&full)?;
            } else {
                OpenOptions::new().write(true).create_new(true).open(&full)?;
            }
        }
        Err(_) => return Err(Error::new(ErrorKind::NotFound, "no such entry")),
    }
    Ok(json!({ "path": full.to_string_lossy() }))
}

/// `args`: path (directory), name, recursive.
pub fn remove(owner: u64, args: &Value) -> Result<Value> {
    let dir = allowed(owner, Path::new(text(args, "path")?), true)?;
    let name = text(args, "name")?;
    if !valid_name(name) {
        return Err(Error::invalid("invalid name"));
    }
    let full = dir.join(name);
    let meta = std::fs::symlink_metadata(&full).map_err(|_| Error::new(ErrorKind::NotFound, "no such entry"))?;
    if meta.is_dir() {
        if args.get("recursive").and_then(Value::as_bool).unwrap_or(false) {
            std::fs::remove_dir_all(&full)?;
        } else {
            std::fs::remove_dir(&full).map_err(|_| Error::new(ErrorKind::Failed, "the directory is not empty"))?;
        }
    } else {
        std::fs::remove_file(&full)?;
    }
    Ok(Value::Null)
}

/// `args`: path, offset, length (at most 4 MiB). Returns `{ base64, size }`.
pub fn read(owner: u64, args: &Value) -> Result<Value> {
    let path = allowed(owner, Path::new(text(args, "path")?), false)?;
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let length = args.get("length").and_then(Value::as_u64).unwrap_or(MAX_CHUNK).min(MAX_CHUNK);
    let mut file = File::open(&path)?;
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(offset))?;
    let mut buffer = Vec::new();
    file.take(length).read_to_end(&mut buffer)?;
    Ok(json!({ "base64": B64.encode(buffer), "size": size }))
}

/// Start a swap-file write. `args`: path, keepExisting. Returns `{ token }`.
pub fn begin_write(owner: u64, args: &Value) -> Result<Value> {
    let target = allowed(owner, Path::new(text(args, "path")?), true)?;
    let keep = args.get("keepExisting").and_then(Value::as_bool).unwrap_or(false);
    let token = NEXT_SWAP.fetch_add(1, Ordering::Relaxed);
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let swap = target.with_file_name(format!(".{name}.aries-swap-{}-{token}", std::process::id()));
    if keep && target.exists() {
        std::fs::copy(&target, &swap)?;
    }
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(!keep).open(&swap)?;
    SWAPS.lock().get_or_insert_with(HashMap::new).insert(token, Swap { owner, target, swap, file });
    Ok(json!({ "token": token }))
}

fn with_swap<R>(owner: u64, args: &Value, f: impl FnOnce(&mut Swap) -> Result<R>) -> Result<R> {
    let token = args.get("token").and_then(Value::as_u64).ok_or_else(|| Error::invalid("missing token"))?;
    let mut guard = SWAPS.lock();
    let swap = guard.as_mut().and_then(|map| map.get_mut(&token)).filter(|swap| swap.owner == owner).ok_or_else(|| Error::invalid("unknown write stream"))?;
    f(swap)
}

/// `args`: token, position, base64.
pub fn write_chunk(owner: u64, args: &Value) -> Result<Value> {
    let position = args.get("position").and_then(Value::as_u64).unwrap_or(0);
    let bytes = B64.decode(text(args, "base64")?).map_err(|error| Error::invalid(error.to_string()))?;
    with_swap(owner, args, |swap| {
        swap.file.seek(SeekFrom::Start(position))?;
        swap.file.write_all(&bytes)?;
        Ok(Value::Null)
    })
}

/// `args`: token, size.
pub fn truncate(owner: u64, args: &Value) -> Result<Value> {
    let size = args.get("size").and_then(Value::as_u64).ok_or_else(|| Error::invalid("missing size"))?;
    with_swap(owner, args, |swap| {
        swap.file.set_len(size)?;
        Ok(Value::Null)
    })
}

/// Replace the target with the swap file.
pub fn commit(owner: u64, args: &Value) -> Result<Value> {
    let token = args.get("token").and_then(Value::as_u64).ok_or_else(|| Error::invalid("missing token"))?;
    let swap = {
        let mut guard = SWAPS.lock();
        let ok = guard.as_ref().and_then(|map| map.get(&token)).is_some_and(|swap| swap.owner == owner);
        if !ok {
            return Err(Error::invalid("unknown write stream"));
        }
        guard.as_mut().and_then(|map| map.remove(&token))
    };
    let Some(swap) = swap else { return Err(Error::invalid("unknown write stream")) };
    swap.file.sync_all()?;
    drop(swap.file);
    std::fs::rename(&swap.swap, &swap.target)?;
    Ok(Value::Null)
}

/// Drop the swap file without touching the target.
pub fn abort(owner: u64, args: &Value) -> Result<Value> {
    let token = args.get("token").and_then(Value::as_u64).ok_or_else(|| Error::invalid("missing token"))?;
    let swap = {
        let mut guard = SWAPS.lock();
        let ok = guard.as_ref().and_then(|map| map.get(&token)).is_some_and(|swap| swap.owner == owner);
        if !ok {
            return Ok(Value::Null);
        }
        guard.as_mut().and_then(|map| map.remove(&token))
    };
    if let Some(swap) = swap {
        drop(swap.file);
        let _ = std::fs::remove_file(swap.swap);
    }
    Ok(Value::Null)
}
