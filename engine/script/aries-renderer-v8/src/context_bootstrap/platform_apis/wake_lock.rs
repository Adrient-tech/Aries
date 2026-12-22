//! Screen Wake Lock. `navigator.wakeLock.request('screen')` takes a systemd
//! logind idle inhibitor plus the desktop ScreenSaver inhibit (see
//! `aries-desktop-bridge::wake_lock`). Locks are released when the page is
//! hidden, as the spec requires. Permission is granted by default.

pub(super) const JS: &str = r####"
if (!secure || !caps.wakeLock) return;
const PRIVATE = {};
const locks = new Set();

class WakeLockSentinel extends EventTarget {
  #id; #released = false; #type;
  constructor(token, id, type) {
    if (token !== PRIVATE) throw new TypeError('Illegal constructor');
    super();
    this.#id = id; this.#type = type; this.onrelease = null;
  }
  get released() { return this.#released; }
  get type() { return this.#type; }
  release() {
    if (this.#released) return P.resolve();
    this.#released = true;
    locks.delete(this);
    try { sync('wake.release', { id: this.#id }); } catch (error) {}
    const event = new Event('release');
    this.dispatchEvent(event);
    if (typeof this.onrelease === 'function') { try { this.onrelease(event); } catch (error) { prelude_failed('wakelock', error); } }
    return P.resolve();
  }
}
tagged(WakeLockSentinel, 'WakeLockSentinel');

class WakeLock {
  constructor(token) { if (token !== PRIVATE) throw new TypeError('Illegal constructor'); }
  request(type) {
    const kind = type === undefined ? 'screen' : String(type);
    if (kind !== 'screen') {
      return P.reject(new TypeError("Failed to execute 'request' on 'WakeLock': The provided value '" + kind + "' is not a valid enum value of type WakeLockType."));
    }
    if (global.document.visibilityState !== 'visible') {
      return P.reject(new DOMEx('The document is not visible.', 'NotAllowedError'));
    }
    return run('perm.request', { name: 'screen-wake-lock' })
      .then((state) => {
        if (state !== 'granted') throw new DOMEx('Wake Lock permission request denied.', 'NotAllowedError');
        return run('wake.acquire', { reason: global.location.hostname + ' is keeping the screen on' });
      })
      .then((reply) => {
        const sentinel = new WakeLockSentinel(PRIVATE, reply.id, 'screen');
        locks.add(sentinel);
        return sentinel;
      });
  }
}
tagged(WakeLock, 'WakeLock');
exposeGlobal('WakeLock', WakeLock);
exposeGlobal('WakeLockSentinel', WakeLockSentinel);

const singleton = new WakeLock(PRIVATE);
defGetter(navigatorPrototype(), 'wakeLock', () => singleton);

const releaseAll = () => { for (const sentinel of [...locks]) sentinel.release(); };
global.document.addEventListener('visibilitychange', () => {
  if (global.document.visibilityState !== 'visible') releaseAll();
});
global.addEventListener('pagehide', releaseAll);
"####;
