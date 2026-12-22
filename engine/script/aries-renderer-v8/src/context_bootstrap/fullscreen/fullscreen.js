(function (native, global) {
  'use strict';
  // Fullscreen API over the native fullscreen channel (fullscreen/channel.rs).
  // The page keeps the fullscreen element stack; `native('mark', ...)` sets the
  // DOM flag that `:fullscreen` matches, and the UA sheet puts the element in
  // the top layer. The window hides its chrome through `enter` / `exit`.
  const { Object, Promise, TypeError, WeakMap } = global;
  const Element = global.Element;
  const Document = global.Document;
  if (typeof Element !== 'function' || typeof Document !== 'function') return;

  const owner = native('open', 0);
  const stack = [];           // fullscreen elements, top last
  const pending = new Map();  // request id -> { resolve, reject, element }
  let polling = 0;

  const domError = (name, message) => new global.DOMException(message, name);
  const doc = () => global.document;

  const fire = (target, type) => {
    for (const name of [type, 'webkit' + type]) {
      try {
        target.dispatchEvent(new global.Event(name, { bubbles: true, composed: true }));
      } catch (e) { /* a detached target cannot dispatch */ }
    }
  };
  // Events go to the element, or to the document when the element left it.
  const fireFor = (element, type) => fire(element.isConnected ? element : doc(), type);

  const schedule = () => {
    if (polling || (pending.size === 0 && stack.length === 0)) return;
    polling = global.setTimeout(poll, pending.size ? 16 : 120);
  };

  function poll() {
    polling = 0;
    const text = native('poll', owner);
    if (text) {
      for (const line of String(text).split('\n')) {
        const [kind, id, message] = line.split('\t');
        if (kind === 'entered' || kind === 'failed') {
          const request = pending.get(Number(id));
          if (!request) continue;
          pending.delete(Number(id));
          if (kind === 'entered') enterElement(request);
          else rejectRequest(request, message || 'The window could not enter fullscreen.');
        } else if (kind === 'exited') {
          fullyExit(false);
        }
      }
    }
    // An element removed from its document leaves fullscreen.
    while (stack.length && !stack[stack.length - 1].isConnected) {
      const removed = stack.pop();
      native('mark', 0, removed, false);
      if (stack.length) native('mark', 0, stack[stack.length - 1], true);
      else native('exit', owner);
      fire(doc(), 'fullscreenchange');
    }
    schedule();
  }

  function enterElement(request) {
    const element = request.element;
    if (!element.isConnected) {
      rejectRequest(request, 'The element is no longer in the document.');
      if (!stack.length) native('exit', owner);
      return;
    }
    if (stack[stack.length - 1] !== element) {
      if (stack.length) native('mark', 0, stack[stack.length - 1], false);
      const index = stack.indexOf(element);
      if (index >= 0) stack.splice(index, 1);
      stack.push(element);
      native('mark', 0, element, true);
    }
    fireFor(element, 'fullscreenchange');
    request.resolve(undefined);
  }

  function rejectRequest(request, message) {
    fireFor(request.element, 'fullscreenerror');
    request.reject(new TypeError(message));
  }

  function fullyExit(tellWindow) {
    const exited = stack.splice(0, stack.length);
    for (const element of exited) native('mark', 0, element, false);
    if (tellWindow) native('exit', owner);
    for (let i = exited.length - 1; i >= 0; i--) fireFor(exited[i], 'fullscreenchange');
    return exited.length > 0;
  }

  const fullscreenEnabled = () => {
    if (!native('available', 0)) return false;
    let frame = null;
    try { frame = global.frameElement; } catch (e) { frame = null; }
    if (!frame) return true; // top level, or a cross-origin frame we cannot inspect
    if (frame.hasAttribute('allowfullscreen')) return true;
    const allow = String(frame.getAttribute('allow') || '');
    return /(^|;)\s*fullscreen(\s|;|$)/.test(allow);
  };

  const userActivated = () => {
    const activation = global.navigator && global.navigator.userActivation;
    return !activation || activation.isActive || stack.length > 0;
  };

  function requestFullscreen(options) {
    const element = this;
    if (!(element instanceof Element)) {
      return Promise.reject(new TypeError("Failed to execute 'requestFullscreen' on 'Element': Illegal invocation"));
    }
    const navigationUI = options && options.navigationUI !== undefined ? String(options.navigationUI) : 'auto';
    if (!['auto', 'show', 'hide'].includes(navigationUI)) {
      return Promise.reject(new TypeError(`The provided value '${navigationUI}' is not a valid enum value of type FullscreenNavigationUI.`));
    }
    let error = null;
    const ns = element.namespaceURI;
    if (!element.isConnected) error = 'The element is not connected.';
    else if (ns !== 'http://www.w3.org/1999/xhtml' && ns !== 'http://www.w3.org/2000/svg' && ns !== 'http://www.w3.org/1998/Math/MathML') error = 'The element is not an HTML, SVG or MathML element.';
    else if (element.localName === 'dialog' && element.matches(':modal')) error = 'A modal dialog cannot be fullscreen.';
    else if (element.matches(':popover-open')) error = 'An open popover cannot be fullscreen.';
    else if (!fullscreenEnabled()) error = 'Fullscreen is not allowed in this document.';
    else if (!userActivated()) error = 'Permissions check failed: requestFullscreen needs a user gesture.';
    else if (global.document.visibilityState === 'hidden') error = 'The document is hidden.';
    if (error) {
      global.queueMicrotask(() => fireFor(element, 'fullscreenerror'));
      return Promise.reject(new TypeError(error));
    }
    return new Promise((resolve, reject) => {
      const id = native('enter', owner);
      if (!id) {
        global.queueMicrotask(() => fireFor(element, 'fullscreenerror'));
        reject(new TypeError('Fullscreen is not available.'));
        return;
      }
      pending.set(id, { resolve, reject, element });
      if (polling) { global.clearTimeout(polling); polling = 0; }
      schedule();
    });
  }

  function exitFullscreen() {
    if (!stack.length) {
      return Promise.reject(new TypeError("Failed to execute 'exitFullscreen' on 'Document': Document not active"));
    }
    const top = stack.pop();
    native('mark', 0, top, false);
    if (stack.length) native('mark', 0, stack[stack.length - 1], true);
    else native('exit', owner);
    return new Promise((resolve) => {
      global.queueMicrotask(() => { fireFor(top, 'fullscreenchange'); resolve(undefined); });
    });
  }

  // The fullscreen element as seen from `root` (a Document or ShadowRoot):
  // an element inside a deeper shadow tree is retargeted to its host.
  const fullscreenElementFor = (root) => {
    let element = stack.length ? stack[stack.length - 1] : null;
    while (element) {
      const node = element.getRootNode();
      if (node === root) return element;
      if (!node || !node.host) return null;
      element = node.host;
    }
    return null;
  };

  const define = (proto, name, descriptor) => {
    if (!proto) return;
    Object.defineProperty(proto, name, Object.assign({ configurable: true, enumerable: true }, descriptor));
  };
  const method = (proto, name, fn, length) => {
    define(proto, name, { value: fn, writable: true });
    Object.defineProperty(fn, 'name', { value: name, configurable: true });
    Object.defineProperty(fn, 'length', { value: length, configurable: true });
  };
  const handler = (proto, type) => {
    const slots = new WeakMap();
    define(proto, 'on' + type, {
      get() { const entry = slots.get(this); return entry ? entry.handler : null; },
      set(value) {
        let entry = slots.get(this);
        if (!entry) {
          entry = { handler: null };
          slots.set(this, entry);
          this.addEventListener(type, (event) => {
            if (typeof entry.handler === 'function') entry.handler.call(this, event);
          });
        }
        entry.handler = typeof value === 'function' ? value : null;
      },
    });
  };

  const request = function requestFullscreen(options) { return requestFullscreen_.call(this, options); };
  const requestFullscreen_ = requestFullscreen;
  method(Element.prototype, 'requestFullscreen', request, 0);
  for (const alias of ['webkitRequestFullscreen', 'webkitRequestFullScreen']) {
    method(Element.prototype, alias, function () { requestFullscreen_.call(this).catch(() => {}); }, 0);
  }
  method(Document.prototype, 'exitFullscreen', function exitFullscreenMethod() { return exitFullscreen(); }, 0);
  for (const alias of ['webkitExitFullscreen', 'webkitCancelFullScreen']) {
    method(Document.prototype, alias, function () { if (stack.length) exitFullscreen(); }, 0);
  }
  for (const name of ['fullscreenElement', 'webkitFullscreenElement', 'webkitCurrentFullScreenElement']) {
    define(Document.prototype, name, { get() { return fullscreenElementFor(this); } });
  }
  if (global.ShadowRoot) {
    define(global.ShadowRoot.prototype, 'fullscreenElement', { get() { return fullscreenElementFor(this); } });
  }
  for (const name of ['fullscreenEnabled', 'webkitFullscreenEnabled']) {
    define(Document.prototype, name, { get() { return fullscreenEnabled(); } });
  }
  for (const name of ['fullscreen', 'webkitIsFullScreen']) {
    define(Document.prototype, name, { get() { return fullscreenElementFor(this) !== null; } });
  }
  for (const type of ['fullscreenchange', 'fullscreenerror']) {
    handler(Document.prototype, type);
    handler(Element.prototype, type);
  }
  const Video = global.HTMLVideoElement;
  if (Video) {
    for (const alias of ['webkitEnterFullscreen', 'webkitEnterFullScreen']) {
      method(Video.prototype, alias, function () { requestFullscreen_.call(this).catch(() => {}); }, 0);
    }
    for (const alias of ['webkitExitFullscreen', 'webkitExitFullScreen']) {
      method(Video.prototype, alias, function () { if (stack[stack.length - 1] === this) exitFullscreen(); }, 0);
    }
    define(Video.prototype, 'webkitSupportsFullscreen', { get() { return fullscreenEnabled(); } });
    define(Video.prototype, 'webkitDisplayingFullscreen', { get() { return stack[stack.length - 1] === this; } });
  }

  // Esc leaves fullscreen, as in every browser. The window also reports its
  // own exits (F11, window manager) through `poll`.
  global.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && stack.length) fullyExit(true);
  }, true);
  global.addEventListener('pagehide', () => {
    if (stack.length) fullyExit(true);
    native('close', owner);
  });
})
