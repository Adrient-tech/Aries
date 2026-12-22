(function (native, global) {
  'use strict';
  // Picture-in-Picture page surface over the request channel
  // (picture_in_picture/channel.rs). The mini player window is the host's.
  const { Object, Symbol, TypeError } = global;
  const domError = (name, message) => new global.DOMException(message, name);
  const HTMLVideoElement = global.HTMLVideoElement;
  if (typeof HTMLVideoElement !== 'function') return;

  let owner = 0, timer = 0;
  const pending = new Map();   // request id -> { resolve, reject, video }
  const windows = new Map();   // window id -> PictureInPictureWindow
  let current = null;          // { video, window, id }
  const tokens = new WeakMap(); let nextToken = 1;
  const tokenOf = (video) => { let t = tokens.get(video); if (!t) { t = nextToken++; tokens.set(video, t); } return t; };
  const disabled = new WeakSet();

  const ensureOwner = () => {
    if (!owner) {
      owner = native('open', 0);
      global.addEventListener('pagehide', () => { if (owner) { native('close', owner); owner = 0; } });
    }
    return owner;
  };
  const startPolling = () => { if (!timer) timer = global.setInterval(poll, 50); };
  const stopPollingIfIdle = () => {
    if (timer && pending.size === 0 && windows.size === 0) { global.clearInterval(timer); timer = 0; }
  };

  const handlerAttribute = (proto, type) => {
    const slot = new WeakMap();
    Object.defineProperty(proto, 'on' + type, {
      configurable: true, enumerable: true,
      get() { return slot.has(this) ? slot.get(this).handler : null; },
      set(handler) {
        let entry = slot.get(this);
        if (!entry) {
          entry = { handler: null }; slot.set(this, entry);
          this.addEventListener(type, (event) => { if (typeof entry.handler === 'function') entry.handler.call(this, event); });
        }
        entry.handler = typeof handler === 'function' ? handler : null;
      },
    });
  };

  class PictureInPictureWindow extends global.EventTarget {
    #width = 0; #height = 0;
    constructor(width, height, guard) {
      if (guard !== guard_token) throw new TypeError('Illegal constructor');
      super(); this.#width = width; this.#height = height;
    }
    get width() { return this.#width; }
    get height() { return this.#height; }
    _resize(width, height) {
      this.#width = width; this.#height = height;
      this.dispatchEvent(new global.Event('resize'));
    }
    _close() { this.#width = 0; this.#height = 0; }
  }
  const guard_token = {};
  handlerAttribute(PictureInPictureWindow.prototype, 'resize');

  class PictureInPictureEvent extends global.Event {
    #window;
    constructor(type, init) {
      if (!init || !init.pictureInPictureWindow) throw new TypeError("Failed to construct 'PictureInPictureEvent': 'pictureInPictureWindow' is required.");
      super(type, init); this.#window = init.pictureInPictureWindow;
    }
    get pictureInPictureWindow() { return this.#window; }
  }

  const fire = (video, type, window) => {
    video.dispatchEvent(new PictureInPictureEvent(type, { bubbles: true, pictureInPictureWindow: window }));
  };

  // The mini player: the video floats over its own page (pinned to a corner,
  // draggable, with a close button). It is never moved in the document,
  // because a removed media element pauses. The window's media strip finds it
  // through `__ariesMini`.
  let floating = null;
  const unfloat = () => {
    if (!floating) return;
    const f = floating; floating = null;
    global.document.removeEventListener('mousemove', f.move, true);
    global.document.removeEventListener('mouseup', f.up, true);
    if (f.saved === null) f.video.removeAttribute('style'); else f.video.setAttribute('style', f.saved);
    f.video.controls = f.controls;
    f.bar.remove(); f.placeholder.remove();
    try { delete global.__ariesMini; } catch (e) { /* not configurable */ }
  };
  const float = (video, width, height) => {
    unfloat();
    const doc = global.document;
    const rect = video.getBoundingClientRect();
    const placeholder = doc.createElement('div');
    placeholder.style.cssText = 'width:' + Math.max(rect.width, 1) + 'px;height:' + Math.max(rect.height, 1) + 'px;background:#000;display:' + (global.getComputedStyle(video).display === 'inline' ? 'inline-block' : 'block');
    if (video.parentNode) video.parentNode.insertBefore(placeholder, video);
    const saved = video.getAttribute('style'), controls = video.controls;
    const w = width || 320, h = height || 180;
    video.style.cssText = (saved || '') + ';position:fixed!important;right:16px!important;bottom:16px!important;left:auto!important;top:auto!important;width:' + w + 'px!important;height:' + h + 'px!important;max-width:none!important;z-index:2147483646!important;background:#000!important;border-radius:10px!important;box-shadow:0 8px 28px rgba(0,0,0,.45)!important;object-fit:contain!important;transform:none!important';
    video.controls = true;
    const bar = doc.createElement('div');
    bar.style.cssText = 'position:fixed;z-index:2147483647;height:22px;width:' + w + 'px;background:rgba(20,20,24,.85);border-radius:10px 10px 0 0;cursor:move;color:#fff;font:12px system-ui,sans-serif;display:flex;align-items:center;justify-content:flex-end;padding:0 8px;box-sizing:border-box';
    const close = doc.createElement('span'); close.textContent = '\u00d7'; close.style.cssText = 'cursor:pointer;font-size:16px;line-height:22px;padding:0 4px';
    bar.appendChild(close); doc.documentElement.appendChild(bar);
    const place = () => { const q = video.getBoundingClientRect(); bar.style.left = q.left + 'px'; bar.style.top = (q.top - 22) + 'px'; };
    place();
    let drag = null;
    bar.addEventListener('mousedown', (e) => { if (e.target === close) return; const q = video.getBoundingClientRect(); drag = { dx: e.clientX - q.left, dy: e.clientY - q.top }; e.preventDefault(); });
    const move = (e) => {
      if (!drag) return;
      const x = Math.min(Math.max(e.clientX - drag.dx, 0), global.innerWidth - w), y = Math.min(Math.max(e.clientY - drag.dy, 22), global.innerHeight - h);
      video.style.setProperty('left', x + 'px', 'important'); video.style.setProperty('top', y + 'px', 'important');
      video.style.setProperty('right', 'auto', 'important'); video.style.setProperty('bottom', 'auto', 'important'); place();
    };
    const up = () => { drag = null; };
    doc.addEventListener('mousemove', move, true); doc.addEventListener('mouseup', up, true);
    floating = { video, saved, controls, bar, placeholder, move, up };
    const exit = () => { if (current && current.video === video) global.document.exitPictureInPicture(); else unfloat(); };
    close.addEventListener('click', exit);
    Object.defineProperty(global, '__ariesMini', { value: { exit, video }, configurable: true, writable: true, enumerable: false });
  };

  const leave = (windowId) => {
    const window = windows.get(windowId);
    windows.delete(windowId);
    if (window) window._close();
    if (current && current.id === windowId) unfloat();
    if (current && current.id === windowId) {
      const video = current.video; current = null;
      if (window) fire(video, 'leavepictureinpicture', window);
    }
    stopPollingIfIdle();
  };

  function poll() {
    if (!owner) return;
    const text = native('poll', owner);
    if (!text) return;
    for (const line of text.split('\n')) {
      const f = line.split('\t');
      if (f[0] === 'entered') {
        const entry = pending.get(Number(f[1])); pending.delete(Number(f[1]));
        const id = Number(f[2]), window = new PictureInPictureWindow(Number(f[3]), Number(f[4]), guard_token);
        if (!entry) { native('exit', owner, id); continue; }
        if (current) leave(current.id);
        windows.set(id, window); current = { video: entry.video, window, id };
        float(entry.video, window.width, window.height);
        fire(entry.video, 'enterpictureinpicture', window);
        entry.resolve(window);
      } else if (f[0] === 'failed') {
        const entry = pending.get(Number(f[1])); pending.delete(Number(f[1]));
        if (entry) entry.reject(domError(f[2] || 'NotSupportedError', f[3] || 'Picture-in-Picture failed.'));
      } else if (f[0] === 'left') {
        leave(Number(f[1]));
      } else if (f[0] === 'resized') {
        const window = windows.get(Number(f[1]));
        if (window) window._resize(Number(f[2]), Number(f[3]));
      }
    }
    stopPollingIfIdle();
  }

  const activated = () => {
    const activation = global.navigator && global.navigator.userActivation;
    return !activation || activation.isActive;
  };

  Object.defineProperty(HTMLVideoElement.prototype, 'requestPictureInPicture', {
    value: function requestPictureInPicture() {
      const video = this;
      if (!(video instanceof HTMLVideoElement)) return Promise.reject(new TypeError('Illegal invocation'));
      if (!native('available', 0)) return Promise.reject(domError('NotSupportedError', 'Picture-in-Picture is not available.'));
      if (disabled.has(video) || video.hasAttribute('disablepictureinpicture')) return Promise.reject(domError('InvalidStateError', 'Picture-in-Picture is disabled for this video.'));
      if (video.readyState === 0) return Promise.reject(domError('InvalidStateError', 'The video has no metadata yet.'));
      if (current && current.video === video) return Promise.resolve(current.window);
      if (!current && !activated()) return Promise.reject(domError('NotAllowedError', 'Picture-in-Picture needs a user gesture.'));
      const id = native('enter', ensureOwner(), tokenOf(video), global.document.title || '', video.videoWidth | 0, video.videoHeight | 0);
      if (!id) return Promise.reject(domError('NotSupportedError', 'Picture-in-Picture is not available.'));
      return new Promise((resolve, reject) => { pending.set(id, { resolve, reject, video }); startPolling(); });
    },
    configurable: true, writable: true, enumerable: true,
  });

  Object.defineProperty(HTMLVideoElement.prototype, 'disablePictureInPicture', {
    configurable: true, enumerable: true,
    get() { return this.hasAttribute('disablepictureinpicture'); },
    set(value) { if (value) this.setAttribute('disablepictureinpicture', ''); else this.removeAttribute('disablepictureinpicture'); },
  });
  for (const type of ['enterpictureinpicture', 'leavepictureinpicture']) handlerAttribute(HTMLVideoElement.prototype, type);

  const documentProto = global.Document && global.Document.prototype;
  if (documentProto) {
    Object.defineProperty(documentProto, 'pictureInPictureEnabled', {
      configurable: true, enumerable: true, get() { return !!native('available', 0); },
    });
    Object.defineProperty(documentProto, 'pictureInPictureElement', {
      configurable: true, enumerable: true, get() { return current ? current.video : null; },
    });
    Object.defineProperty(documentProto, 'exitPictureInPicture', {
      value: function exitPictureInPicture() {
        if (!current) return Promise.reject(domError('InvalidStateError', 'No element is in Picture-in-Picture.'));
        const { id } = current;
        native('exit', ensureOwner(), id);
        leave(id);
        return Promise.resolve();
      },
      configurable: true, writable: true, enumerable: true,
    });
  }

  for (const [name, value] of [['PictureInPictureWindow', PictureInPictureWindow], ['PictureInPictureEvent', PictureInPictureEvent]]) {
    Object.defineProperty(value.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(global, name, { value, writable: true, configurable: true, enumerable: false });
  }
})
