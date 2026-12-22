//! `FileSystemObserver` and `FileSystemChangeRecord`.
//!
//! Handles from the pickers (real disk paths) are watched through the
//! desktop bridge operations `fsa.watch`, `fsa.changes` and `fsa.unwatch`.
//! Handles from `navigator.storage.getDirectory()` (the origin private file
//! system) are watched through [`native_opfs`], which starts the same kind of
//! watch over the OPFS catalog (entry identity and content version, no file
//! contents are read). Both feed `aries-fs-observer`, which rescans on a timer,
//! compares snapshots and recognises moves by entry identity. The script polls
//! `fsa.changes` every 250 ms while an observer has an active observation.
//!
//! Limits are those of `aries-fs-observer`: 64 observations per process, 20000
//! entries and 32 levels per tree. A tree over the limit reports an `unknown`
//! record rather than claiming removals. A disk tree is never watched outside the
//! paths the user picked: the bridge refuses any other path.

use aries_fs_observer::{ScanError, Scanner, Snapshot};
use aries_storage_service::{EntryKind, OpfsBucketKey, OpfsError, OpfsPath, SharedStorageService};

/// Scans an origin-private directory or file through the storage service.
struct OpfsScanner {
    service: SharedStorageService,
    key: OpfsBucketKey,
    path: OpfsPath,
    recursive: bool,
}

fn entry_kind(kind: EntryKind) -> aries_fs_observer::Kind {
    match kind {
        EntryKind::Directory => aries_fs_observer::Kind::Directory,
        EntryKind::File => aries_fs_observer::Kind::File,
    }
}

impl Scanner for OpfsScanner {
    fn scan(&self) -> Result<Snapshot, ScanError> {
        let result = self.service.with_opfs(|opfs| {
            opfs.snapshot_tree(&self.key, &self.path, self.recursive, aries_fs_observer::MAX_ENTRIES)
        });
        let tree = match result {
            Ok(tree) => tree,
            // The watched entry was removed: an empty snapshot reports its disappearance.
            Err(OpfsError::NotFound(_)) => return Ok(Snapshot::default()),
            Err(error) => return Err(ScanError(error.to_string())),
        };
        let mut snapshot = Snapshot { truncated: tree.truncated, ..Snapshot::default() };
        for entry in std::iter::once(&tree.root).chain(tree.entries.iter()) {
            snapshot.entries.insert(
                entry.components.clone(),
                aries_fs_observer::Entry {
                    kind: entry_kind(entry.kind),
                    identity: Some(entry.entry_id),
                    version: entry.version_id,
                    size: entry.size,
                },
            );
        }
        Ok(snapshot)
    }
}

/// `native.opfs(handle, recursive)`: starts watching an OPFS handle and returns
/// the observation id (read with `fsa.changes`), or `null` when `handle` is not
/// an origin-private handle.
pub(super) fn native_opfs<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let owner = super::owner_of(scope, &args);
    let recursive = args.get(1).boolean_value(scope);
    let Ok(handle) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let Some(target) = crate::context_bootstrap::opfs::observer_target(scope, handle) else {
        rv.set_null();
        return;
    };
    let scanner = OpfsScanner {
        service: target.service,
        key: target.key,
        path: target.path,
        recursive,
    };
    match aries_fs_observer::watch(owner, Box::new(scanner)) {
        Ok(id) => rv.set_double(id as f64),
        Err(error) => crate::util::throw_type_error(scope, &error.to_string()),
    }
}

pub(super) const JS: &str = r####"
if (!secure || typeof global.FileSystemObserver === 'function') return;
const POLL_MS = 250;
const MAX_BATCHES_PER_POLL = 16;
const observers = new WeakMap();   // FileSystemObserver -> { callback, watches, timer }
const records = new WeakMap();     // FileSystemChangeRecord -> fields
const recordToken = {};

function need(observer) {
  const state = observers.get(observer);
  if (!state) throw new TypeError('Illegal invocation');
  return state;
}

class FileSystemChangeRecord {
  constructor(token, fields) {
    if (token !== recordToken) throw new TypeError('Illegal constructor');
    records.set(this, fields);
  }
  get root() { return records.get(this).root; }
  get changedHandle() { return records.get(this).changedHandle; }
  get relativePathComponents() { return records.get(this).relativePathComponents.slice(); }
  get relativePathMovedFrom() { const from = records.get(this).relativePathMovedFrom; return from ? from.slice() : null; }
  get type() { return records.get(this).type; }
}
tagged(FileSystemChangeRecord, 'FileSystemChangeRecord');
for (const name of ['root', 'changedHandle', 'relativePathComponents', 'relativePathMovedFrom', 'type']) {
  Obj.defineProperty(FileSystemChangeRecord.prototype, name, { enumerable: true });
}

async function resolveHandle(root, components, kind) {
  if (!components.length) return root;
  try {
    let directory = root;
    for (let index = 0; index < components.length - 1; index++) directory = await directory.getDirectoryHandle(components[index]);
    const last = components[components.length - 1];
    return kind === 'directory' ? await directory.getDirectoryHandle(last) : await directory.getFileHandle(last);
  } catch (error) {
    return null; // already gone again
  }
}

async function makeRecord(watch, change) {
  const gone = change.type === 'disappeared' || change.type === 'errored' || change.type === 'unknown';
  const changedHandle = gone ? null : await resolveHandle(watch.root, change.path, change.kind);
  return new FileSystemChangeRecord(recordToken, {
    root: watch.root,
    changedHandle,
    relativePathComponents: change.type === 'errored' || change.type === 'unknown' ? [] : change.path,
    relativePathMovedFrom: change.movedFrom || null,
    type: change.type,
  });
}

function stopWatch(watch) {
  try { sync('fsa.unwatch', { id: watch.id }); } catch (error) { /* already stopped */ }
}

function schedule(observer, state) {
  if (state.timer || !state.watches.size) return;
  state.timer = sTimeout(() => { state.timer = 0; poll(observer, state); }, POLL_MS);
}

async function poll(observer, state) {
  const batch = [];
  for (const watch of [...state.watches.values()]) {
    let reply;
    try { reply = sync('fsa.changes', { id: watch.id, max: MAX_BATCHES_PER_POLL }); } catch (error) { state.watches.delete(watch.key); continue; }
    for (const changes of reply.batches) {
      for (const change of changes) batch.push(await makeRecord(watch, change));
    }
    if (reply.stopped) state.watches.delete(watch.key);
  }
  if (batch.length && state.connected) {
    try { state.callback.call(observer, batch, observer); } catch (error) { prelude_failed('FileSystemObserver', error); }
  }
  schedule(observer, state);
}

async function sameEntry(left, right) {
  if (left === right) return true;
  const a = fsHandleInfo.get(left), b = fsHandleInfo.get(right);
  if (a && b) return a.path === b.path;
  try { return await left.isSameEntry(right); } catch (error) { return false; }
}

async function observeHandle(observer, state, handle, options) {
  if (!handle || typeof handle !== 'object' || !(global.FileSystemHandle && handle instanceof global.FileSystemHandle)) {
    throw new TypeError("Failed to execute 'observe' on 'FileSystemObserver': parameter 1 is not of type 'FileSystemHandle'.");
  }
  const recursive = !!(options && options.recursive);
  const picked = fsHandleInfo.get(handle);
  let id;
  if (picked) {
    id = (await run('fsa.watch', { path: picked.path, recursive })).id;
  } else {
    id = native.opfs(handle, recursive);
    if (id === null || id === undefined) throw new DOMEx('This kind of handle cannot be observed.', 'NotSupportedError');
  }
  state.connected = true;
  // Observing the same entry again replaces the earlier observation.
  for (const [key, watch] of [...state.watches]) {
    if (await sameEntry(watch.root, handle)) { stopWatch(watch); state.watches.delete(key); }
  }
  const key = state.next++;
  state.watches.set(key, { key, id, root: handle, recursive });
  schedule(observer, state);
}

class FileSystemObserver {
  constructor(callback) {
    if (arguments.length < 1) throw new TypeError("Failed to construct 'FileSystemObserver': 1 argument required, but only 0 present.");
    if (typeof callback !== 'function') throw new TypeError("Failed to construct 'FileSystemObserver': The callback provided as parameter 1 is not a function.");
    observers.set(this, { callback, watches: new Map(), timer: 0, connected: true, next: 1 });
  }
  observe(handle, options) {
    let state;
    try { state = need(this); } catch (error) { return P.reject(error); }
    return observeHandle(this, state, handle, options);
  }
  unobserve(handle) {
    const state = need(this);
    for (const [key, watch] of [...state.watches]) {
      sameEntry(watch.root, handle).then((same) => {
        if (same && state.watches.get(key) === watch) { stopWatch(watch); state.watches.delete(key); }
      });
    }
  }
  disconnect() {
    const state = need(this);
    for (const watch of state.watches.values()) stopWatch(watch);
    state.watches.clear();
    state.connected = false;
  }
}
tagged(FileSystemObserver, 'FileSystemObserver');
exposeGlobal('FileSystemObserver', FileSystemObserver);
exposeGlobal('FileSystemChangeRecord', FileSystemChangeRecord);
"####;
