//! Push API client: `registration.pushManager.subscribe()`, `getSubscription()`,
//! `permissionState()` and `PushSubscription` backed by a real push server.
//!
//! The engine's own PushManager keeps a local stand-in subscription. This module
//! replaces the three methods so `subscribe()` generates keys (P-256 + auth
//! secret, RFC 8291) and registers them with the push server configured in
//! `aries-desktop-bridge::push` (VAPID application server key is passed on).
//! If no push server is configured, `subscribe()` rejects with NotSupportedError.
//! Receiving a message and firing the service worker `push` event are not done here.

pub(super) const JS: &str = r####"
const PushManagerClass = global.PushManager;
if (!secure || typeof PushManagerClass !== 'function' || !global.navigator.serviceWorker) return;
const proto = PushManagerClass.prototype;
const SubscriptionProto = global.PushSubscription ? global.PushSubscription.prototype : Obj.prototype;

// The page-visible PushManager does not expose its registration, so find it by identity.
function scopeOf(manager) {
  return global.navigator.serviceWorker.getRegistrations().then((list) => {
    const found = list.find((registration) => registration.pushManager === manager);
    if (!found) throw new DOMEx('No active Service Worker registration.', 'InvalidStateError');
    return found.scope;
  });
}
function toBuffer(bytes) { return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength); }

function makeSubscription(scope, data) {
  const subscription = Obj.create(SubscriptionProto);
  const p256dh = b64urlToBytes(data.p256dh), auth = b64urlToBytes(data.auth);
  const key = data.applicationServerKey ? toBuffer(b64urlToBytes(data.applicationServerKey)) : null;
  Obj.defineProperties(subscription, {
    endpoint: { value: data.endpoint, enumerable: true },
    expirationTime: { value: null, enumerable: true },
    options: { value: { userVisibleOnly: true, applicationServerKey: key }, enumerable: true },
    getKey: { value: function getKey(name) {
      if (name === 'p256dh') return toBuffer(p256dh);
      if (name === 'auth') return toBuffer(auth);
      return null;
    } },
    toJSON: { value: function toJSON() { return { endpoint: data.endpoint, expirationTime: null, keys: { p256dh: data.p256dh, auth: data.auth } }; } },
    unsubscribe: { value: function unsubscribe() { return run('push.unsubscribe', { scope }); } },
  });
  return subscription;
}

defMethod(proto, 'permissionState', function permissionState() {
  let state = 'prompt';
  try { state = sync('perm.query', { name: 'notifications' }); } catch (error) {}
  return P.resolve(state);
});
defMethod(proto, 'getSubscription', function getSubscription() {
  return scopeOf(this).then((scope) => run('push.get', { scope }).then((data) => (data ? makeSubscription(scope, data) : null)));
});
defMethod(proto, 'subscribe', function subscribe(options) {
  const manager = this;
  return scopeOf(manager).then((scope) => {
    if (!options || options.userVisibleOnly !== true) throw new DOMEx('Push subscriptions without userVisibleOnly are not supported.', 'NotSupportedError');
    const key = options.applicationServerKey;
    let encoded = '';
    if (typeof key === 'string') encoded = key;
    else if (key !== undefined && key !== null) {
      const bytes = toBytes(key);
      if (!bytes) throw new TypeError("Failed to execute 'subscribe' on 'PushManager': applicationServerKey is not a BufferSource or string.");
      encoded = bytesToB64url(bytes);
    }
    return run('perm.request', { name: 'notifications' }).then((state) => {
      if (state !== 'granted') throw new DOMEx('Registration failed - permission denied', 'NotAllowedError');
      return run('push.subscribe', { scope, applicationServerKey: encoded });
    }).then((data) => makeSubscription(scope, data));
  });
});
"####;
