//! `navigator.permissions.query()` for the permissions the desktop bridge keeps.
//!
//! The engine's own answer only knows DevTools overrides ("prompt" otherwise).
//! When it says "prompt", this layer replaces the state with the saved decision
//! of the bridge's permission store, so what the page reads matches what the
//! APIs do. `change` events are not produced for later changes.

pub(super) const JS: &str = r####"
const Permissions = global.Permissions;
if (!Permissions || !Permissions.prototype.query) return;
const original = Permissions.prototype.query;
const known = { 'notifications': 'notifications', 'geolocation': 'geolocation', 'clipboard-read': 'clipboard-read',
  'clipboard-write': 'clipboard-write', 'microphone': 'microphone', 'screen-wake-lock': 'screen-wake-lock', 'push': 'notifications' };
defMethod(Permissions.prototype, 'query', function query(descriptor) {
  const result = original.call(this, descriptor);
  const name = descriptor && known[descriptor.name];
  if (!name) return result;
  return result.then((status) => {
    if (status.state === 'prompt') {
      let saved = 'prompt';
      try { saved = sync('perm.query', { name }); } catch (error) {}
      if (saved !== 'prompt') Obj.defineProperty(status, 'state', { get() { return saved; }, configurable: true, enumerable: true });
    }
    return status;
  });
});
"####;
