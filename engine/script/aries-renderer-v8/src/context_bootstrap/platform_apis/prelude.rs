//! Helpers shared by every platform API module. Runs first, inside the bundle
//! function, so modules can use these names directly. Page scripts cannot reach
//! any of it: the bundle function's scope is private.

pub(super) const JS: &str = r####"
// Intrinsics captured before page scripts can change them.
const P = global.Promise, Obj = global.Object, Refl = global.Reflect;
const JSONx = global.JSON, parseJson = JSONx.parse.bind(JSONx), stringifyJson = JSONx.stringify.bind(JSONx);
const sTimeout = global.setTimeout.bind(global);
const DOMEx = global.DOMException;

function prelude_failed(name, error) {
  try { if (typeof global.reportError === 'function') global.reportError(error); } catch (e) {}
}

// Bridge error kinds -> DOMException names.
function domError(kind, message) {
  const names = { unavailable: 'NotSupportedError', denied: 'NotAllowedError', cancelled: 'AbortError',
    timeout: 'TimeoutError', 'not-found': 'NotFoundError', 'type-mismatch': 'TypeMismatchError', failed: 'UnknownError' };
  if (kind === 'invalid') return new TypeError(message);
  return new DOMEx(message, names[kind] || 'UnknownError');
}
function unwrap(text) {
  const reply = parseJson(text);
  if (reply.error) throw domError(reply.error.kind, reply.error.message);
  return reply.ok;
}
// Short operations, answered on this thread.
function sync(op, args) { return unwrap(native.call(op, stringifyJson(args || {}))); }
// Any operation, answered later from a worker thread.
function run(op, args) {
  return new P((resolve, reject) => {
    let id;
    try { id = native.start(op, stringifyJson(args || {})); } catch (error) { reject(error); return; }
    let tries = 0;
    const tick = () => {
      let text;
      try { text = native.poll(id); } catch (error) { reject(error); return; }
      if (text === undefined) { tries++; sTimeout(tick, tries < 20 ? 10 : tries < 100 ? 40 : 150); return; }
      try { resolve(unwrap(text)); } catch (error) { reject(error); }
    };
    sTimeout(tick, 5);
  });
}

let caps = {};
try { caps = sync('caps'); } catch (error) { caps = {}; }

function activation() {
  const ua = global.navigator && global.navigator.userActivation;
  return ua ? ua.isActive : true;
}
const secure = !!global.isSecureContext;

// Results of work started earlier arrive as events (clicks, speech end, ...).
const handlers = new Map();
let hubTimer = 0, hubCount = 0, refSeq = 1;
function nextRef() { return refSeq++; }
function pump() {
  hubTimer = 0;
  let list = [];
  try { list = sync('events.drain').events; } catch (error) { list = []; }
  for (const event of list) {
    const byRef = handlers.get(event.kind);
    const handler = byRef && byRef.get(event.data.ref);
    if (handler) { try { handler(event.data); } catch (error) { prelude_failed('event', error); } }
  }
  if (hubCount > 0) hubTimer = sTimeout(pump, 100);
}
// Returns a function that stops listening.
function listen(kind, ref, handler) {
  let byRef = handlers.get(kind);
  if (!byRef) { byRef = new Map(); handlers.set(kind, byRef); }
  byRef.set(ref, handler);
  hubCount++;
  if (!hubTimer) hubTimer = sTimeout(pump, 100);
  let active = true;
  return () => { if (active && byRef.get(ref) === handler) { active = false; byRef.delete(ref); hubCount--; } };
}

// Picker handle -> { path, name, writable }. Written by file_pickers, read by file_system_observer.
const fsHandleInfo = new WeakMap();

// Definition helpers.
function def(object, name, value) {
  Obj.defineProperty(object, name, { value, writable: true, configurable: true, enumerable: false });
}
function defMethod(object, name, fn) {
  Obj.defineProperty(object, name, { value: fn, writable: true, configurable: true, enumerable: true });
}
function defGetter(object, name, getter) {
  Obj.defineProperty(object, name, { get: getter, configurable: true, enumerable: true });
}
function tagged(cls, name) {
  Obj.defineProperty(cls.prototype, Symbol.toStringTag, { value: name, configurable: true });
  return cls;
}
function exposeGlobal(name, value) { def(global, name, value); }
function navigatorPrototype() {
  return (global.Navigator && global.Navigator.prototype) || Obj.getPrototypeOf(global.navigator);
}
function illegalConstructor() { throw new TypeError('Illegal constructor'); }

// Event helpers: call the on<type> property and dispatch to listeners.
function fire(target, event, handlerName) {
  let handler = null;
  try { handler = target['on' + (handlerName || event.type)]; } catch (error) {}
  target.dispatchEvent(event);
  return handler;
}
function makeEvent(type, props) {
  const event = new Event(type);
  if (props) for (const key of Obj.keys(props)) Obj.defineProperty(event, key, { value: props[key], enumerable: true });
  return event;
}

// Bytes and text.
const utf8 = new global.TextEncoder(), utf8d = new global.TextDecoder();
function bytesToB64(bytes) {
  let text = '';
  for (let i = 0; i < bytes.length; i += 0x8000) text += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  return global.btoa(text);
}
function b64ToBytes(b64) {
  const text = global.atob(b64), bytes = new Uint8Array(text.length);
  for (let i = 0; i < text.length; i++) bytes[i] = text.charCodeAt(i);
  return bytes;
}
function b64urlToBytes(text) {
  return b64ToBytes(text.replace(/-/g, '+').replace(/_/g, '/'));
}
function bytesToB64url(bytes) { return bytesToB64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, ''); }
function toBytes(source) {
  if (source instanceof ArrayBuffer) return new Uint8Array(source);
  if (ArrayBuffer.isView(source)) return new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
  return null;
}
"####;
