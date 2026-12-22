//! File System Access: `showOpenFilePicker`, `showSaveFilePicker`,
//! `showDirectoryPicker` and the file and directory handles they return.
//!
//! The pickers are the desktop's own dialogs (xdg-desktop-portal FileChooser). A
//! page can only use paths the user picked in them (and children of a picked
//! directory); the native side enforces that, not this script. Writes go to a swap
//! file that replaces the target when the stream closes.
//!
//! Handle objects inherit from `FileSystemFileHandle` / `FileSystemDirectoryHandle`
//! (the engine's origin-private classes), so `instanceof` works, but each method is
//! replaced by a disk-backed one. Not provided: saving handles in IndexedDB or
//! `postMessage` (they cannot be cloned) and permission re-prompts after a page
//! reload. `startIn` only accepts a handle, not the well-known directory names.
//! `FileSystemObserver` is in `file_system_observer`.

pub(super) const JS: &str = r####"
if (!secure || !caps.picker || typeof global.showOpenFilePicker === 'function') return;
const FileHandleBase = global.FileSystemFileHandle ? global.FileSystemFileHandle.prototype : Obj.prototype;
const DirHandleBase = global.FileSystemDirectoryHandle ? global.FileSystemDirectoryHandle.prototype : Obj.prototype;
const CHUNK = 3 * 1024 * 1024; // multiple of 3: each chunk is independent base64
const info = fsHandleInfo; // handle -> { path, name, writable } (shared with file_system_observer)

const MIME = { txt: 'text/plain', html: 'text/html', htm: 'text/html', css: 'text/css', js: 'text/javascript', json: 'application/json',
  csv: 'text/csv', md: 'text/markdown', xml: 'application/xml', pdf: 'application/pdf', png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg',
  gif: 'image/gif', webp: 'image/webp', svg: 'image/svg+xml', mp3: 'audio/mpeg', wav: 'audio/wav', mp4: 'video/mp4', webm: 'video/webm', zip: 'application/zip' };
function mimeFor(name) { const at = name.lastIndexOf('.'); return at < 0 ? '' : MIME[name.slice(at + 1).toLowerCase()] || ''; }
function baseName(path) { return path.slice(path.lastIndexOf('/') + 1); }
function checkName(name) {
  if (typeof name !== 'string' || name === '' || name === '.' || name === '..' || name.includes('/')) throw new TypeError('Name is not allowed.');
}

function filtersFrom(options) {
  const filters = [];
  for (const type of (options && options.types) || []) {
    const mimes = [], globs = [];
    for (const key of Obj.keys(type.accept || {})) {
      mimes.push(key);
      for (const extension of [].concat(type.accept[key])) globs.push('*' + extension);
    }
    filters.push({ label: type.description || 'Files', mimes, globs });
  }
  if (!filters.length || !(options && options.excludeAcceptAllOption)) filters.push({ label: 'All files', mimes: [], globs: ['*'] });
  return filters;
}
function pickerGuard() {
  if (global.top !== global) return P.reject(new DOMEx('File pickers are only available in top-level pages.', 'SecurityError'));
  if (!activation()) return P.reject(new DOMEx('File picker requires a user gesture.', 'SecurityError'));
  return null;
}
function startIn(options) {
  const given = options && options.startIn;
  const known = given && typeof given === 'object' ? info.get(given) : null;
  return known ? known.path : undefined;
}

function makeHandle(path, kind, writable) {
  const handle = Obj.create(kind === 'file' ? fileHandleProto : dirHandleProto);
  info.set(handle, { path, name: baseName(path), writable });
  return handle;
}
function need(handle, kind) {
  const entry = info.get(handle);
  if (!entry) throw new TypeError('Illegal invocation');
  return entry;
}

const common = {
  name: { get() { return need(this).name; }, enumerable: true, configurable: true },
  isSameEntry: { value: function isSameEntry(other) { const a = info.get(this), b = info.get(other); return P.resolve(!!a && !!b && a.path === b.path); }, writable: true, configurable: true, enumerable: true },
  queryPermission: { value: function queryPermission(descriptor) {
    const mode = descriptor && descriptor.mode === 'readwrite' ? 'readwrite' : 'read';
    return P.resolve(mode === 'read' || need(this).writable ? 'granted' : 'prompt');
  }, writable: true, configurable: true, enumerable: true },
  requestPermission: { value: function requestPermission(descriptor) {
    const mode = descriptor && descriptor.mode === 'readwrite' ? 'readwrite' : 'read';
    return P.resolve(mode === 'read' || need(this).writable ? 'granted' : 'denied');
  }, writable: true, configurable: true, enumerable: true },
};

function readFile(path) {
  const meta = sync('fsa.stat', { path });
  const parts = [];
  const step = (offset) => {
    if (offset >= meta.size) return P.resolve();
    return run('fsa.read', { path, offset, length: CHUNK }).then((reply) => { parts.push(b64ToBytes(reply.base64)); return step(offset + CHUNK); });
  };
  return step(0).then(() => ({ parts, meta }));
}

const fileHandleProto = Obj.create(FileHandleBase, Obj.assign({
  kind: { get() { need(this); return 'file'; }, enumerable: true, configurable: true },
  getFile: { value: function getFile() {
    try {
      const entry = need(this);
      return readFile(entry.path).then(({ parts, meta }) => new global.File(parts, entry.name, { type: mimeFor(entry.name), lastModified: meta.lastModified }));
    } catch (error) { return P.reject(error); }
  }, writable: true, configurable: true, enumerable: true },
  createWritable: { value: function createWritable(options) {
    try {
      const entry = need(this);
      if (!entry.writable) return P.reject(new DOMEx('The handle was not granted write access.', 'NotAllowedError'));
      if (typeof global.WritableStream !== 'function') return P.reject(new DOMEx('WritableStream is not available.', 'NotSupportedError'));
      return run('fsa.begin_write', { path: entry.path, keepExisting: !!(options && options.keepExistingData) }).then((reply) => new FileSystemWritableFileStream(reply.token));
    } catch (error) { return P.reject(error); }
  }, writable: true, configurable: true, enumerable: true },
}, common));

function iterate(entry) {
  const { entries } = sync('fsa.list', { path: entry.path });
  return entries.map((item) => {
    const child = sync('fsa.child', { path: entry.path, name: item.name, kind: item.kind, create: false });
    return [item.name, makeHandle(child.path, item.kind, entry.writable)];
  });
}
const dirHandleProto = Obj.create(DirHandleBase, Obj.assign({
  kind: { get() { need(this); return 'directory'; }, enumerable: true, configurable: true },
  getFileHandle: { value: function getFileHandle(name, options) {
    try { checkName(name); const entry = need(this); const child = sync('fsa.child', { path: entry.path, name, kind: 'file', create: !!(options && options.create) }); return P.resolve(makeHandle(child.path, 'file', entry.writable)); }
    catch (error) { return P.reject(error); }
  }, writable: true, configurable: true, enumerable: true },
  getDirectoryHandle: { value: function getDirectoryHandle(name, options) {
    try { checkName(name); const entry = need(this); const child = sync('fsa.child', { path: entry.path, name, kind: 'directory', create: !!(options && options.create) }); return P.resolve(makeHandle(child.path, 'directory', entry.writable)); }
    catch (error) { return P.reject(error); }
  }, writable: true, configurable: true, enumerable: true },
  removeEntry: { value: function removeEntry(name, options) {
    try { checkName(name); const entry = need(this); sync('fsa.remove', { path: entry.path, name, recursive: !!(options && options.recursive) }); return P.resolve(); }
    catch (error) { return P.reject(error); }
  }, writable: true, configurable: true, enumerable: true },
  resolve: { value: function resolve(other) {
    try {
      const base = need(this).path, target = info.get(other);
      if (!target) return P.resolve(null);
      if (target.path === base) return P.resolve([]);
      return P.resolve(target.path.startsWith(base + '/') ? target.path.slice(base.length + 1).split('/') : null);
    } catch (error) { return P.reject(error); }
  }, writable: true, configurable: true, enumerable: true },
  entries: { value: async function* entries() { for (const pair of iterate(need(this))) yield pair; }, writable: true, configurable: true, enumerable: true },
  keys: { value: async function* keys() { for (const pair of iterate(need(this))) yield pair[0]; }, writable: true, configurable: true, enumerable: true },
  values: { value: async function* values() { for (const pair of iterate(need(this))) yield pair[1]; }, writable: true, configurable: true, enumerable: true },
}, common));
Obj.defineProperty(dirHandleProto, Symbol.asyncIterator, { value: dirHandleProto.entries, writable: true, configurable: true });

// Writable stream: data goes to a swap file; close() replaces the target.
const WritableBase = typeof global.WritableStream === 'function' ? global.WritableStream : class {};
class FileSystemWritableFileStream extends WritableBase {
  #state;
  constructor(token) {
    const state = { token, position: 0, size: 0 };
    super({
      write(chunk) { return writeChunk(state, chunk); },
      close() { return run('fsa.commit', { token }); },
      abort() { return run('fsa.abort', { token }); },
    });
    this.#state = state;
  }
  write(data) { return writeChunk(this.#state, data); }
  seek(position) { this.#state.position = position; return P.resolve(); }
  truncate(size) {
    const state = this.#state;
    return run('fsa.truncate', { token: state.token, size }).then(() => { state.size = size; if (state.position > size) state.position = size; });
  }
}
tagged(FileSystemWritableFileStream, 'FileSystemWritableFileStream');

function writeChunk(state, chunk) {
  let command = chunk;
  if (!(chunk && typeof chunk === 'object' && typeof chunk.type === 'string' && !(chunk instanceof Blob))) command = { type: 'write', data: chunk };
  if (command.type === 'seek') { state.position = command.position; return P.resolve(); }
  if (command.type === 'truncate') return run('fsa.truncate', { token: state.token, size: command.size }).then(() => { state.size = command.size; });
  if (command.type !== 'write') return P.reject(new TypeError('Invalid write command.'));
  if (command.position !== undefined && command.position !== null) state.position = command.position;
  const data = command.data;
  const bytesPromise = typeof data === 'string' ? P.resolve(utf8.encode(data))
    : data instanceof Blob ? blobBytes(data) : P.resolve(toBytes(data));
  return bytesPromise.then((bytes) => {
    if (!bytes) throw new TypeError('Unsupported data for write().');
    const step = (offset) => {
      if (offset >= bytes.length) return P.resolve();
      const piece = bytes.subarray(offset, offset + CHUNK);
      return run('fsa.write', { token: state.token, position: state.position + offset, base64: bytesToB64(piece) }).then(() => step(offset + CHUNK));
    };
    return step(0).then(() => { state.position += bytes.length; if (state.position > state.size) state.size = state.position; });
  });
}
function blobBytes(blob) { return blob.arrayBuffer().then((buffer) => new Uint8Array(buffer)); }

function pick(op, options, extra) {
  return run(op, Obj.assign({ title: options && options.title, filters: filtersFrom(options), startIn: startIn(options),
    mode: options && options.mode === 'readwrite' ? 'readwrite' : 'read' }, extra));
}
exposeGlobal('showOpenFilePicker', function showOpenFilePicker(options) {
  const blocked = pickerGuard(); if (blocked) return blocked;
  const multiple = !!(options && options.multiple);
  return pick('picker.open', options, { multiple, directory: false, title: 'Open' }).then((reply) => {
    if (!reply.paths.length) throw new DOMEx('The user aborted a request.', 'AbortError');
    const writable = !!(options && options.mode === 'readwrite');
    return reply.paths.map((path) => makeHandle(path, 'file', writable));
  });
});
exposeGlobal('showSaveFilePicker', function showSaveFilePicker(options) {
  const blocked = pickerGuard(); if (blocked) return blocked;
  return pick('picker.save', options, { suggestedName: options && options.suggestedName, title: 'Save' }).then((reply) => {
    if (!reply.paths.length) throw new DOMEx('The user aborted a request.', 'AbortError');
    return makeHandle(reply.paths[0], 'file', true);
  });
});
exposeGlobal('showDirectoryPicker', function showDirectoryPicker(options) {
  const blocked = pickerGuard(); if (blocked) return blocked;
  return pick('picker.open', Obj.assign({}, options, { types: undefined, excludeAcceptAllOption: true }), { multiple: false, directory: true, title: 'Select folder' }).then((reply) => {
    if (!reply.paths.length) throw new DOMEx('The user aborted a request.', 'AbortError');
    return makeHandle(reply.paths[0], 'directory', !!(options && options.mode === 'readwrite'));
  });
});
"####;
