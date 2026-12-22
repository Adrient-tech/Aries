//! Desktop notifications for `new Notification()`.
//!
//! The engine's own `Notification` class validates options and keeps the page-visible
//! state. This module subclasses it so that, when permission is granted, the
//! notification is also shown by the desktop (`org.freedesktop.Notifications`), and
//! clicks / closing come back as `click` and `close` events. `Notification.permission`
//! and `requestPermission()` read and write the bridge's permission store
//! ("default" is the web name for "prompt"). Not covered: notifications created by
//! a service worker (`registration.showNotification`) and remote icon/image
//! download (only local file icons are passed to the desktop).

pub(super) const JS: &str = r####"
const Native = global.Notification;
if (typeof Native !== 'function' || !caps.notifications) return;
const REF = Symbol('notification-ref');
const webState = (state) => (state === 'prompt' ? 'default' : state);

function show(notification, title) {
  const ref = nextRef();
  notification[REF] = { ref, id: 0, closeRequested: false, stop: [] };
  const entry = notification[REF];
  const forward = (kind, type) => entry.stop.push(listen(kind, ref, () => {
    const event = new Event(type);
    notification.dispatchEvent(event);
    const handler = notification['on' + type];
    if (typeof handler === 'function') { try { handler.call(notification, event); } catch (error) { prelude_failed('notification', error); } }
    if (type === 'click') { try { global.focus(); } catch (error) {} }
    if (type === 'close') { for (const stop of entry.stop) stop(); entry.stop = []; }
  }));
  forward('notification-show', 'show');
  forward('notification-click', 'click');
  forward('notification-close', 'close');
  const sticky = !!notification.requireInteraction;
  if (!sticky) sTimeout(() => { for (const stop of entry.stop) stop(); entry.stop = []; }, 120000);
  const actions = [];
  try { for (const a of notification.actions || []) actions.push({ action: a.action, title: a.title }); } catch (error) {}
  run('notify.show', {
    ref, title: String(title), body: notification.body, icon: notification.icon, tag: notification.tag,
    silent: notification.silent === true, requireInteraction: sticky, actions,
  }).then((reply) => {
    entry.id = reply.id;
    if (entry.closeRequested) { try { sync('notify.close', { id: entry.id }); } catch (error) {} }
  }, () => {
    for (const stop of entry.stop) stop(); entry.stop = [];
    const event = new Event('error');
    notification.dispatchEvent(event);
    if (typeof notification.onerror === 'function') { try { notification.onerror(event); } catch (error) {} }
  });
}

class Notification extends Native {
  constructor(...args) {
    super(...args);
    // The engine may hand back its own object; make sure this class's methods are in the chain.
    if (Obj.getPrototypeOf(this) !== new.target.prototype) Obj.setPrototypeOf(this, new.target.prototype);
    let state = 'prompt';
    try { state = sync('perm.query', { name: 'notifications' }); } catch (error) {}
    if (state === 'granted' && secure) show(this, args[0]);
    else sTimeout(() => {
      const event = new Event('error');
      this.dispatchEvent(event);
      if (typeof this.onerror === 'function') { try { this.onerror(event); } catch (error) {} }
    }, 0);
  }
  close() {
    super.close();
    const entry = this[REF];
    if (!entry) return;
    entry.closeRequested = true;
    if (entry.id) { try { sync('notify.close', { id: entry.id }); } catch (error) {} }
  }
  static get permission() {
    let state = 'prompt';
    try { state = sync('perm.query', { name: 'notifications' }); } catch (error) {}
    return webState(state);
  }
  static requestPermission(callback) {
    const result = run('perm.request', { name: 'notifications' }).then(webState, () => 'denied');
    if (typeof callback === 'function') result.then((value) => { try { callback(value); } catch (error) { prelude_failed('notification', error); } });
    return result;
  }
}
Obj.defineProperty(Notification, 'name', { value: 'Notification', configurable: true });
exposeGlobal('Notification', Notification);
"####;
