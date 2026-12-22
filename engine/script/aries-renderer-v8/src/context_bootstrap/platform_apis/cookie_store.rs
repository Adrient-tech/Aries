//! Cookie Store API (`cookieStore`, `CookieChangeEvent`), built on `document.cookie`.
//!
//! What this covers: `get`, `getAll`, `set`, `delete`, `change` events; HttpOnly
//! cookies are invisible, as the spec requires for pages.
//! What it cannot do yet: `document.cookie` returns only name and value, so the
//! other fields of a returned cookie are defaults (`path: "/"`, `domain: null`,
//! `expires: null`, `sameSite: "strict"`, `secure` from the page scheme). Change
//! events for cookies set by the network or another tab appear after the next
//! poll (every 500 ms while a `change` listener exists). `cookieStore` in service
//! workers is not provided here. Reading real attributes needs a native accessor
//! on the cookie jar; see the report.

pub(super) const JS: &str = r####"
if (!secure || typeof global.cookieStore !== 'undefined') return;
const doc = global.document;
const PRIVATE = {};

function readAll() {
  const out = [];
  const raw = doc.cookie;
  if (!raw) return out;
  for (const part of raw.split('; ')) {
    const at = part.indexOf('=');
    out.push(at < 0 ? { name: '', value: part } : { name: part.slice(0, at), value: part.slice(at + 1) });
  }
  return out;
}
function toItem(cookie) {
  return { name: cookie.name, value: cookie.value, domain: null, path: '/', expires: null,
    secure: global.location.protocol === 'https:', sameSite: 'strict', partitioned: false };
}
function filterFrom(args) {
  if (args.length === 0) return {};
  const first = args[0];
  if (typeof first === 'string') return { name: first };
  if (first && typeof first === 'object') {
    if (first.name === undefined && first.url === undefined) throw new TypeError('CookieStoreGetOptions must have a name or a url.');
    if (first.url !== undefined) {
      const url = new URL(first.url, global.location.href);
      if (url.origin !== global.location.origin || url.pathname !== global.location.pathname && !global.location.pathname.startsWith(url.pathname)) {
        throw new TypeError('The url must match the document URL.');
      }
    }
    return { name: first.name };
  }
  throw new TypeError('Invalid cookie filter.');
}
function checkText(text, what) {
  if (/[\u0000-\u001f\u007f;]/.test(text)) throw new TypeError('Cookie ' + what + ' contains invalid characters.');
}

const watchers = { timer: 0 };
let snapshot = null;
function takeSnapshot() { snapshot = new Map(readAll().map((c) => [c.name, c.value])); }
function diff(store) {
  if (!snapshot) { takeSnapshot(); return; }
  const now = new Map(readAll().map((c) => [c.name, c.value]));
  const changed = [], deleted = [];
  for (const [name, value] of now) if (snapshot.get(name) !== value) changed.push(toItem({ name, value }));
  for (const [name, value] of snapshot) if (!now.has(name)) deleted.push(toItem({ name, value }));
  snapshot = now;
  if (changed.length || deleted.length) {
    const event = new CookieChangeEvent('change', { changed, deleted });
    store.dispatchEvent(event);
    if (typeof store.onchange === 'function') { try { store.onchange(event); } catch (error) { prelude_failed('cookiestore', error); } }
  }
}

class CookieChangeEvent extends Event {
  #changed; #deleted;
  constructor(type, init) {
    super(type, init);
    this.#changed = Obj.freeze((init && init.changed ? [...init.changed] : []));
    this.#deleted = Obj.freeze((init && init.deleted ? [...init.deleted] : []));
  }
  get changed() { return this.#changed; }
  get deleted() { return this.#deleted; }
}
tagged(CookieChangeEvent, 'CookieChangeEvent');

function watch(store) {
  if (watchers.timer) return;
  takeSnapshot();
  const poll = () => { diff(store); watchers.timer = sTimeout(poll, 500); };
  watchers.timer = sTimeout(poll, 500);
}

class CookieStore extends EventTarget {
  #onchange = null;
  constructor(token) { if (token !== PRIVATE) throw new TypeError('Illegal constructor'); super(); }
  get onchange() { return this.#onchange; }
  set onchange(handler) { this.#onchange = typeof handler === 'function' ? handler : null; if (this.#onchange) watch(this); }
  addEventListener(type, listener, options) {
    super.addEventListener(type, listener, options);
    if (type === 'change') watch(this);
  }
  get(...args) {
    try { const filter = filterFrom(args); const found = readAll().find((c) => filter.name === undefined || c.name === filter.name); return P.resolve(found ? toItem(found) : null); }
    catch (error) { return P.reject(error); }
  }
  getAll(...args) {
    try { const filter = filterFrom(args); return P.resolve(readAll().filter((c) => filter.name === undefined || c.name === filter.name).map(toItem)); }
    catch (error) { return P.reject(error); }
  }
  set(...args) {
    try {
      let options;
      if (args.length === 1 && args[0] && typeof args[0] === 'object') options = args[0];
      else if (args.length >= 2) options = { name: args[0], value: args[1] };
      else throw new TypeError('set() needs a name and a value, or a CookieInit dictionary.');
      const name = String(options.name === undefined ? '' : options.name), value = String(options.value === undefined ? '' : options.value);
      checkText(name, 'name'); checkText(value, 'value');
      if (name.includes('=')) throw new TypeError('Cookie name contains "=".');
      if (name === '' && value.includes('=')) throw new TypeError('A cookie with an empty name cannot contain "=" in its value.');
      let text = name + '=' + value + '; path=' + (options.path === undefined ? '/' : String(options.path));
      if (options.expires !== undefined && options.expires !== null) text += '; expires=' + new Date(options.expires).toUTCString();
      if (options.domain) text += '; domain=' + String(options.domain);
      text += '; samesite=' + (options.sameSite === undefined ? 'strict' : String(options.sameSite));
      if (global.location.protocol === 'https:') text += '; secure';
      if (options.partitioned) text += '; partitioned';
      doc.cookie = text;
      if (snapshot) diff(this);
      return P.resolve();
    } catch (error) { return P.reject(error); }
  }
  delete(...args) {
    try {
      const options = typeof args[0] === 'string' ? { name: args[0] } : (args[0] || {});
      if (options.name === undefined) throw new TypeError('delete() needs a name.');
      const name = String(options.name);
      checkText(name, 'name');
      let text = name + '=; path=' + (options.path === undefined ? '/' : String(options.path)) + '; expires=Thu, 01 Jan 1970 00:00:00 GMT';
      if (options.domain) text += '; domain=' + String(options.domain);
      doc.cookie = text;
      if (snapshot) diff(this);
      return P.resolve();
    } catch (error) { return P.reject(error); }
  }
}
tagged(CookieStore, 'CookieStore');
exposeGlobal('CookieStore', CookieStore);
exposeGlobal('CookieChangeEvent', CookieChangeEvent);
const store = new CookieStore(PRIVATE);
Obj.defineProperty(global, 'cookieStore', { get() { return store; }, configurable: true, enumerable: true });
"####;
