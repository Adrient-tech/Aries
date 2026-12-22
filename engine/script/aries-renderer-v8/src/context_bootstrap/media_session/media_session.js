(function (native, global) {
  'use strict';
  // Media Session additions: MediaMetadata, mediaSession.metadata,
  // setPositionState, and the desktop (MPRIS) bridge. `native` is null in
  // builds without media support; everything then stays page-local.
  const { Object, Symbol, TypeError } = global;
  const MediaSessionCtor = global.MediaSession;
  if (typeof MediaSessionCtor !== 'function') return;
  const proto = MediaSessionCtor.prototype;
  const ACTIONS = ['play', 'pause', 'seekbackward', 'seekforward', 'previoustrack', 'nexttrack', 'skipad', 'stop', 'seekto', 'togglemicrophone', 'togglecamera', 'hangup'];

  const absolute = (url) => { try { return new global.URL(String(url), global.location.href).href; } catch (e) { return ''; } };

  class MediaMetadata {
    #title = ''; #artist = ''; #album = ''; #artwork = [];
    constructor(init) {
      init = init || {};
      this.#title = init.title === undefined ? '' : String(init.title);
      this.#artist = init.artist === undefined ? '' : String(init.artist);
      this.#album = init.album === undefined ? '' : String(init.album);
      this.artwork = init.artwork === undefined ? [] : init.artwork;
    }
    get title() { return this.#title; }
    set title(value) { this.#title = String(value); sync(); }
    get artist() { return this.#artist; }
    set artist(value) { this.#artist = String(value); sync(); }
    get album() { return this.#album; }
    set album(value) { this.#album = String(value); sync(); }
    get artwork() { return this.#artwork; }
    set artwork(list) {
      if (list === null || typeof list !== 'object' || typeof list[Symbol.iterator] !== 'function') throw new TypeError('artwork must be a sequence.');
      const out = [];
      for (const item of list) {
        if (!item || item.src === undefined) throw new TypeError('MediaImage.src is required.');
        const src = absolute(item.src);
        if (!src) throw new TypeError('MediaImage.src is not a valid URL.');
        out.push(Object.freeze({ src, sizes: item.sizes === undefined ? '' : String(item.sizes), type: item.type === undefined ? '' : String(item.type) }));
      }
      this.#artwork = out; sync();
    }
  }
  Object.defineProperty(MediaMetadata.prototype, Symbol.toStringTag, { value: 'MediaMetadata', configurable: true });
  Object.defineProperty(global, 'MediaMetadata', { value: MediaMetadata, writable: true, configurable: true, enumerable: false });

  const state = new WeakMap(); // MediaSession -> { metadata, handlers, position }
  const stateOf = (session) => {
    let entry = state.get(session);
    if (!entry) { entry = { metadata: null, handlers: new Map(), position: null }; state.set(session, entry); }
    return entry;
  };

  // ---- desktop bridge
  let sessionId = 0, timer = 0, pendingSync = false;
  const activeSession = () => (global.navigator && global.navigator.mediaSession) || null;
  const elementPlayback = () => {
    for (const element of global.document ? global.document.querySelectorAll('video,audio') : []) {
      if (!element.paused && !element.ended) return element;
    }
    return null;
  };

  const sync = () => {
    if (!native || pendingSync) return;
    pendingSync = true;
    Promise.resolve().then(() => {
      pendingSync = false;
      const session = activeSession();
      if (!session) return;
      const entry = stateOf(session);
      if (!sessionId) sessionId = native('register', 0);
      const meta = entry.metadata;
      const art = meta && meta.artwork.length ? meta.artwork[meta.artwork.length - 1].src : '';
      const position = entry.position;
      let playback = session.playbackState;
      // Without an explicit state, follow the page's playing media element.
      if (playback === 'none' && elementPlayback()) playback = 'playing';
      // Playing media with no page metadata shows the page title.
      const fallback = !meta && playback === 'playing' ? global.document.title : '';
      native('update', sessionId, meta || fallback ? 2 : 1, meta ? meta.title : fallback, meta ? meta.artist : '', meta ? meta.album : '', art,
        position && position.duration ? position.duration : -1, playback,
        position ? position.position : -1, position ? position.rate : 0,
        Array.from(entry.handlers.keys()).join(','));
      if (!timer && playback !== 'none') timer = global.setInterval(poll, 250);
    });
  };

  const runAction = (session, line) => {
    const [name, value] = line.split(':');
    const entry = stateOf(session);
    let action = name, details = { action: name };
    if (name === 'seekby') {
      const offset = parseFloat(value);
      action = offset < 0 ? 'seekbackward' : 'seekforward';
      details = { action, seekOffset: Math.abs(offset) };
      if (!entry.handlers.has(action) && entry.handlers.has('seekto') && entry.position) {
        action = 'seekto'; details = { action, seekTime: Math.max(0, entry.position.position + offset) };
      }
    } else if (name === 'seekto') {
      details = { action: 'seekto', seekTime: parseFloat(value) };
    }
    const handler = entry.handlers.get(action);
    if (handler) {
      try { handler(details); } catch (error) { try { global.reportError(error); } catch (e) {} }
      return;
    }
    // No page handler: act on the media element like the browser would.
    const playing = elementPlayback();
    const any = playing || (global.document && global.document.querySelector('video,audio'));
    if (!any) return;
    if (action === 'play') any.play && any.play().catch(() => { });
    else if (action === 'pause' || action === 'stop') any.pause();
    else if (action === 'seekto') any.currentTime = details.seekTime;
    else if (action === 'seekforward') any.currentTime += details.seekOffset || 10;
    else if (action === 'seekbackward') any.currentTime -= details.seekOffset || 10;
  };

  const poll = () => {
    const session = activeSession();
    if (!session || !sessionId) return;
    const lines = native('take', sessionId);
    if (lines) for (const line of lines.split('\n')) runAction(session, line);
  };

  // ---- the page-facing surface
  Object.defineProperty(proto, 'metadata', {
    configurable: true, enumerable: true,
    get() { return stateOf(this).metadata; },
    set(value) {
      if (value !== null && !(value instanceof MediaMetadata)) throw new TypeError("Failed to set the 'metadata' property on 'MediaSession': The provided value is not of type 'MediaMetadata'.");
      stateOf(this).metadata = value; sync();
    },
  });

  const position = {
    value: function setPositionState(state) {
      const entry = stateOf(this);
      if (state === undefined || state === null || Object.keys(state).length === 0) { entry.position = null; sync(); return; }
      const duration = state.duration, rate = state.playbackRate === undefined ? 1 : state.playbackRate;
      const at = state.position === undefined ? 0 : state.position;
      if (!(duration >= 0) || !isFinite(duration)) throw new TypeError('duration must be a non-negative number.');
      if (!(at >= 0 && at <= duration)) throw new TypeError('position must be between 0 and duration.');
      if (!rate || !isFinite(rate)) throw new TypeError('playbackRate must be non-zero.');
      entry.position = { duration, position: at, rate: Math.abs(rate) }; sync();
    },
    configurable: true, writable: true, enumerable: true,
  };
  Object.defineProperty(proto, 'setPositionState', position);

  // Keep the engine's own handler registry and mirror names for the desktop.
  const originalSet = proto.setActionHandler;
  Object.defineProperty(proto, 'setActionHandler', {
    value: function setActionHandler(action, handler) {
      originalSet.call(this, action, handler);
      const entry = stateOf(this);
      if (typeof handler === 'function') entry.handlers.set(String(action), handler); else entry.handlers.delete(String(action));
      sync();
    },
    configurable: true, writable: true, enumerable: true,
  });

  const playbackDescriptor = Object.getOwnPropertyDescriptor(proto, 'playbackState');
  if (playbackDescriptor && playbackDescriptor.set) {
    Object.defineProperty(proto, 'playbackState', {
      configurable: true, enumerable: true, get: playbackDescriptor.get,
      set(value) { playbackDescriptor.set.call(this, value); sync(); },
    });
  }

  if (native) {
    // Playing media drives the desktop state when the page sets nothing.
    for (const type of ['play', 'pause', 'ended']) global.addEventListener(type, () => sync(), true);
    global.addEventListener('pagehide', () => {
      if (timer) global.clearInterval(timer);
      if (sessionId) { native('unregister', sessionId); sessionId = 0; }
    });
  }
})
