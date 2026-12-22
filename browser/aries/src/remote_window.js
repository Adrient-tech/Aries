// W20: cross-process window stand-ins (see .agents/design/process-model.md).
//
// Installed at document start in every renderer process when renderer-per-site
// is on. A cross-site `window.open` returns a stand-in WindowProxy for a page
// that runs in another process; a popup whose opener lives in another process
// sees a stand-in as `window.opener`. Stand-ins expose only the cross-origin
// Window members (postMessage, close, closed, focus, blur, location setters,
// window/self/frames/top/parent, opener, length) and throw a SecurityError for
// everything else, like a real cross-origin WindowProxy.
//
// Nothing here is trusted: the browser checks that a tab only talks over its
// own links and stamps message origins against the sender's process site.
// The outbox is drained by the host with __ariesRemoteDrain(); incoming
// messages arrive through __ariesRemoteDeliver(json).
(() => {
  'use strict';
  if (globalThis.__ariesRemoteDrain || window.top !== window) return;
  const CONFIG = /*ARIES_REMOTE_CONFIG*/ { site: '', openerLink: '', namedWindows: {} };

  const outbox = [];
  const standIns = new Map();
  const namedLinks = new Map();
  const LOCAL_MARK = '__aries_local_';
  // The link of the opener when it lives in another process (see `opener` below).
  let openerLink = CONFIG.openerLink || '';
  let openerRemote = false;
  for (const [name, link] of Object.entries(CONFIG.namedWindows || {})) namedLinks.set(name, link);
  // A popup opened by `window.open()` of a page in this process carries its
  // link in its name; the page must not see it.
  try {
    if (typeof window.name === 'string' && window.name.startsWith(LOCAL_MARK)) window.name = '';
  } catch (_) {}
  const closedLinks = new Set();
  const ports = new Map();
  const nativeOpen = window.open;
  const nativeClose = window.close;
  const define = (name, value) =>
    Object.defineProperty(globalThis, name, { value, configurable: false, enumerable: false, writable: false });

  const securityError = (what) =>
    new DOMException(`Blocked a frame from accessing a cross-origin frame (${String(what)}).`, 'SecurityError');
  const cloneError = (what) =>
    new DOMException(`${what} could not be cloned to another process.`, 'DataCloneError');

  // ---- site check (same rule as the browser's site key) ----------------------------
  let siteScheme = '';
  let siteHost = '';
  try {
    const site = new URL(CONFIG.site);
    siteScheme = site.protocol;
    siteHost = site.hostname;
  } catch (_) {}
  const sameSite = (url) =>
    url.protocol === siteScheme &&
    (url.hostname === siteHost || url.hostname.endsWith('.' + siteHost));

  // ---- structured clone over JSON -------------------------------------------------
  const toBase64 = (bytes) => {
    let text = '';
    for (let i = 0; i < bytes.length; i += 0x8000) {
      text += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    }
    return btoa(text);
  };
  const fromBase64 = (text) => {
    const raw = atob(text);
    const bytes = new Uint8Array(raw.length);
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
    return bytes;
  };
  const viewTypes = {
    Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array,
    Float32Array, Float64Array, BigInt64Array, BigUint64Array, DataView,
  };
  const errorTypes = { Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError };

  function encode(value, transferPorts, link) {
    const seen = new Map();
    const walk = (v) => {
      if (v === null) return null;
      switch (typeof v) {
        case 'boolean':
        case 'string':
          return v;
        case 'number':
          if (Number.isFinite(v) && !Object.is(v, -0)) return v;
          return { $: 'num', v: Object.is(v, -0) ? '-0' : String(v) };
        case 'undefined':
          return { $: 'u' };
        case 'bigint':
          return { $: 'big', v: v.toString() };
        case 'symbol':
        case 'function':
          throw cloneError(typeof v);
      }
      if (seen.has(v)) return { $: 'ref', i: seen.get(v) };
      const index = seen.size;
      seen.set(v, index);
      if (typeof MessagePort !== 'undefined' && v instanceof MessagePort) {
        if (!transferPorts.includes(v)) throw cloneError('A MessagePort that is not transferred');
        const id = `${Date.now().toString(36)}${Math.random().toString(36).slice(2)}`;
        ports.set(id, { port: v, link });
        v.onmessage = (event) => send({ t: 'port', link, port: id, data: encode(event.data, [], link) });
        return { $: 'port', i: index, id };
      }
      if (v instanceof Date) return { $: 'date', i: index, v: v.getTime() };
      if (v instanceof RegExp) return { $: 're', i: index, s: v.source, f: v.flags };
      if (v instanceof ArrayBuffer) return { $: 'ab', i: index, v: toBase64(new Uint8Array(v)) };
      if (ArrayBuffer.isView(v)) {
        const kind = Object.keys(viewTypes).find((name) => v instanceof viewTypes[name]) || 'Uint8Array';
        const bytes = new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
        return { $: 'view', i: index, k: kind, v: toBase64(bytes) };
      }
      if (v instanceof Map) return { $: 'map', i: index, e: [...v].map(([k, x]) => [walk(k), walk(x)]) };
      if (v instanceof Set) return { $: 'set', i: index, e: [...v].map(walk) };
      if (Array.isArray(v)) {
        const items = [];
        for (let i = 0; i < v.length; i++) items.push(walk(v[i]));
        return { $: 'arr', i: index, e: items };
      }
      if (v instanceof Error) {
        const name = errorTypes[v.name] ? v.name : 'Error';
        return { $: 'err', i: index, n: name, m: String(v.message), s: v.stack ? String(v.stack) : '' };
      }
      if (v instanceof Boolean || v instanceof Number || v instanceof String) {
        return { $: 'box', i: index, k: v.constructor.name, v: v.valueOf() };
      }
      if (typeof Blob !== 'undefined' && v instanceof Blob) throw cloneError('A Blob');
      if (typeof ImageBitmap !== 'undefined' && v instanceof ImageBitmap) throw cloneError('An ImageBitmap');
      if (v === window || standInIds.has(v)) throw cloneError('A Window');
      const entries = [];
      for (const key of Object.keys(v)) entries.push([key, walk(v[key])]);
      return { $: 'obj', i: index, e: entries };
    };
    return walk(value);
  }

  function decode(data, link) {
    const made = [];
    const received = [];
    const walk = (v) => {
      if (v === null || typeof v !== 'object') return v;
      const keep = (value) => {
        if (typeof v.i === 'number') made[v.i] = value;
        return value;
      };
      switch (v.$) {
        case 'num': return Number(v.v === '-0' ? -0 : v.v);
        case 'u': return undefined;
        case 'big': return BigInt(v.v);
        case 'ref': return made[v.i];
        case 'date': return keep(new Date(v.v));
        case 're': return keep(new RegExp(v.s, v.f));
        case 'ab': return keep(fromBase64(v.v).buffer);
        case 'view': {
          const bytes = fromBase64(v.v);
          const Type = viewTypes[v.k] || Uint8Array;
          if (Type === DataView) return keep(new DataView(bytes.buffer));
          return keep(new Type(bytes.buffer, 0, bytes.byteLength / (Type.BYTES_PER_ELEMENT || 1)));
        }
        case 'map': {
          const map = keep(new Map());
          for (const [k, x] of v.e) map.set(walk(k), walk(x));
          return map;
        }
        case 'set': {
          const set = keep(new Set());
          for (const x of v.e) set.add(walk(x));
          return set;
        }
        case 'arr': {
          const array = keep([]);
          for (const x of v.e) array.push(walk(x));
          return array;
        }
        case 'err': {
          const Type = errorTypes[v.n] || Error;
          const error = keep(new Type(v.m));
          if (v.s) error.stack = v.s;
          return error;
        }
        case 'box': {
          const Box = { Boolean, Number, String }[v.k] || Object;
          return keep(new Box(v.v));
        }
        case 'port': {
          // A port transferred from the other process: a local channel whose
          // far end forwards to it.
          const channel = new MessageChannel();
          ports.set(v.id, { port: channel.port1, link });
          channel.port1.onmessage = (event) => send({ t: 'port', link, port: v.id, data: encode(event.data, [], link) });
          received.push(channel.port2);
          return keep(channel.port2);
        }
        case 'obj': {
          const object = keep({});
          for (const [k, x] of v.e) object[k] = walk(x);
          return object;
        }
      }
      return undefined;
    };
    return { value: walk(data), ports: received };
  }

  // ---- window objects --------------------------------------------------------------
  // One page-side object per link. While the popup shares this renderer process
  // it forwards to the real window (so same-site access stays synchronous:
  // document, location, frames, named access, closed, focus, postMessage...).
  // When the popup moves to another process the router sends `backend`, the
  // real window is dropped and the same object turns into a stand-in that
  // exposes the cross-origin members only and talks through the router. The
  // object the page holds never changes, so nothing is retargeted inside V8.
  const standInIds = new WeakMap(); // object -> link
  const nativeToProxy = new WeakMap(); // real window -> our object
  const entries = new Map(); // link -> { proxy, state }
  const aliasIn = new Map(); // link the router uses -> link this page chose
  const send = (message) => outbox.push(message);
  const resolveUrl = (url) => String(new URL(String(url), location.href));
  const remoteNames = [
    'closed', 'location', 'window', 'self', 'frames', 'top', 'parent', 'opener', 'length',
    'postMessage', 'close', 'focus', 'blur',
  ];
  const unmark = (value) => (typeof value === 'string' && value.startsWith(LOCAL_MARK) ? '' : value);

  function windowFor(link, native) {
    const known = entries.get(link);
    if (known) return known.proxy;
    const state = { link, native: native || null };
    const navigate = (url) => send({ t: 'navigate', link, url: resolveUrl(url) });
    const standInLocation = Object.freeze(
      Object.create(null, {
        href: { set: navigate, get() { throw securityError('location.href'); }, enumerable: true },
        replace: { value: navigate, enumerable: true },
      })
    );
    const members = {
      postMessage(message, targetOrigin, transfer) {
        let options = targetOrigin;
        if (typeof targetOrigin === 'string' || targetOrigin === undefined) {
          options = { targetOrigin: targetOrigin === undefined ? '/' : targetOrigin, transfer: transfer || [] };
        }
        let origin = String(options.targetOrigin ?? '/');
        if (origin === '/') origin = globalThis.location.origin;
        if (origin !== '*') {
          try { origin = new URL(origin).origin; } catch (_) { throw new DOMException('Invalid target origin', 'SyntaxError'); }
        }
        const transferPorts = Array.from(options.transfer || []);
        const data = encode(message, transferPorts, link);
        send({ t: 'post', link, data, targetOrigin: origin, origin: globalThis.location.origin });
      },
      close() { send({ t: 'close', link }); },
      focus() { send({ t: 'focus', link }); },
      blur() {},
    };
    const remoteGet = (key) => {
      if (key === 'closed') return closedLinks.has(link);
      if (key === 'location') return standInLocation;
      if (key === 'window' || key === 'self' || key === 'frames' || key === 'top' || key === 'parent') return proxy;
      if (key === 'opener') return null;
      if (key === 'length') return 0;
      if (key === 'then' || key === Symbol.toPrimitive) return undefined;
      if (key === Symbol.toStringTag) return 'Window';
      if (Object.prototype.hasOwnProperty.call(members, key)) return members[key];
      throw securityError(key);
    };
    // Methods of the real window must run with the real window as `this`;
    // the bound copy is cached so `w.close === w.close`. Constructors and
    // classes (they have a `prototype`) are returned as they are.
    const boundCache = new WeakMap();
    const wrap = (value) => {
      if (value === state.native) return proxy;
      if (typeof value === 'function' && !('prototype' in value)) {
        let bound = boundCache.get(value);
        if (!bound) {
          const real = state.native;
          bound = (...args) => Reflect.apply(value, real, args);
          boundCache.set(value, bound);
        }
        return bound;
      }
      return value;
    };
    const target = Object.create(null);
    const proxy = new Proxy(target, {
      get(_, key) {
        const real = state.native;
        if (!real) return remoteGet(key);
        if (key === 'then') return undefined;
        if (key === 'closed' && closedLinks.has(link)) return true;
        const value = Reflect.get(real, key);
        return key === 'name' ? unmark(value) : wrap(value);
      },
      set(_, key, value) {
        if (state.native) return Reflect.set(state.native, key, value);
        if (key === 'location') { navigate(value); return true; }
        throw securityError(key);
      },
      has(_, key) { return state.native ? Reflect.has(state.native, key) : remoteNames.includes(key); },
      ownKeys() { return state.native ? Reflect.ownKeys(state.native) : []; },
      getOwnPropertyDescriptor(_, key) {
        if (!state.native) throw securityError(key);
        const descriptor = Reflect.getOwnPropertyDescriptor(state.native, key);
        // The proxy target has no such property: a descriptor must be configurable.
        if (descriptor) descriptor.configurable = true;
        return descriptor;
      },
      defineProperty(_, key, descriptor) {
        if (!state.native) throw securityError(key);
        return Reflect.defineProperty(state.native, key, descriptor) && descriptor.configurable !== false;
      },
      deleteProperty(_, key) {
        if (!state.native) throw securityError(key);
        return Reflect.deleteProperty(state.native, key);
      },
      getPrototypeOf() { return state.native ? Reflect.getPrototypeOf(state.native) : null; },
      setPrototypeOf(_, prototype) {
        if (!state.native) throw securityError('prototype');
        return Reflect.setPrototypeOf(state.native, prototype);
      },
      preventExtensions() {
        if (state.native) return false;
        throw securityError('preventExtensions');
      },
    });
    standInIds.set(proxy, link);
    entries.set(link, { proxy, state });
    if (state.native) nativeToProxy.set(state.native, proxy);
    return proxy;
  }
  const standInFor = (link) => windowFor(link, null);

  // A message's `source` is the real popup window while the link is local;
  // give the page the object it got from `window.open` instead.
  const sourceDescriptor = typeof MessageEvent === 'function'
    ? Object.getOwnPropertyDescriptor(MessageEvent.prototype, 'source') : null;
  if (sourceDescriptor && sourceDescriptor.get) {
    Object.defineProperty(MessageEvent.prototype, 'source', {
      configurable: true,
      enumerable: sourceDescriptor.enumerable,
      get() {
        const source = sourceDescriptor.get.call(this);
        return (source && nativeToProxy.get(source)) || source;
      },
    });
  }

  // ---- window.open ----------------------------------------------------------------
  // Every popup that keeps its opener returns one of the objects above:
  //  - another site: a stand-in from the start (its own process);
  //  - the same site or a blank page: the real window behind the object, until
  //    the popup navigates to another site and the host moves it.
  // noopener/noreferrer and special targets (_self, _parent, _top) stay native.
  if (siteHost && /^https?:$/.test(siteScheme)) {
    const newLink = () => {
      const bytes = new Uint32Array(2);
      crypto.getRandomValues(bytes);
      return bytes[0].toString(36) + bytes[1].toString(36);
    };
    window.open = function open(url = '', target = '_blank', features = '') {
      const flags = String(features).toLowerCase();
      const name = target == null ? '' : String(target);
      if (name === '_self' || name === '_parent' || name === '_top' || /noopener|noreferrer/.test(flags)) {
        return nativeOpen.apply(this, arguments);
      }
      const special = name === '' || name === '_blank';
      const text = String(url);
      let absolute = null;
      try { absolute = text === '' ? null : new URL(text, location.href); } catch (_) {}
      const web = !!absolute && /^https?:$/.test(absolute.protocol);
      // A window this tab opened before.
      if (!special && namedLinks.has(name) && !closedLinks.has(namedLinks.get(name))) {
        const link = namedLinks.get(name);
        const entry = entries.get(link);
        if (!(entry && entry.state.native)) {
          // It runs in another process now.
          if (web) send({ t: 'navigate', link, url: absolute.href });
          send({ t: 'focus', link });
          return windowFor(link, null);
        }
        const reused = nativeOpen.apply(this, arguments);
        return reused ? (nativeToProxy.get(reused) || entry.proxy) : null;
      }
      if (web && !sameSite(absolute)) {
        // The native call keeps popup blocking and user-activation rules: the
        // browser only opens a remote popup that a native popup announced.
        const link = newLink();
        const native = nativeOpen.call(this, 'about:blank', '__aries_remote_' + link, flags);
        if (!native) return null;
        try { native.close(); } catch (_) {}
        if (!special) namedLinks.set(name, link);
        send({ t: 'open', link, url: absolute.href, name: special ? '' : name });
        return windowFor(link, null);
      }
      // Same site (or a blank page): a real popup next to this page, behind our object.
      const link = newLink();
      // An unnamed popup carries its link in a marker name that the popup's
      // first script removes again; a named one is claimed by name.
      const native = special
        ? nativeOpen.call(this, url, LOCAL_MARK + link, features)
        : nativeOpen.apply(this, arguments);
      if (!native) return null;
      if (!special) {
        namedLinks.set(name, link);
        send({ t: 'local', link, name });
      }
      return windowFor(link, native);
    };
  }

  // ---- window.opener and window.close() in a popup ----------------------------------
  // `openerLink` is known when the popup started in another process, or is told
  // (`opener-remote`) when its opener moved away. Until then a popup next to its
  // opener sees the real opener.
  {
    const descriptor =
      Object.getOwnPropertyDescriptor(window, 'opener') ||
      Object.getOwnPropertyDescriptor(Object.getPrototypeOf(window), 'opener');
    let replaced = false;
    let replacement = null;
    if (descriptor) {
      Object.defineProperty(window, 'opener', {
        configurable: true,
        enumerable: true,
        get() {
          if (replaced) return replacement;
          const real = descriptor.get ? descriptor.get.call(window) : null;
          if (openerLink && (openerRemote || !real)) return standInFor(openerLink);
          return real;
        },
        set(value) {
          // `opener` is [Replaceable]: assigning (usually null) shadows it.
          replaced = true;
          replacement = value;
          if (value === null) send({ t: 'sever', link: openerLink || 'self' });
        },
      });
    }
    window.close = function close() {
      send({ t: 'selfclose', link: openerLink || 'self' });
      return nativeClose.apply(this, arguments);
    };
  }

  // ---- host interface ----------------------------------------------------------------
  define('__ariesRemoteDrain', () => (outbox.length ? JSON.stringify(outbox.splice(0)) : null));
  define('__ariesRemoteDeliver', (json) => {
    let message;
    try { message = JSON.parse(json); } catch (_) { return; }
    if (!message || typeof message.link !== 'string') return;
    if (message.t === 'alias') {
      // The router's id for a window this page opened, next to the id the page chose.
      if (typeof message.as === 'string') aliasIn.set(message.as, message.link);
      return;
    }
    if (aliasIn.has(message.link)) message.link = aliasIn.get(message.link);
    switch (message.t) {
      case 'post': {
        const target = String(message.targetOrigin);
        if (target !== '*' && target !== location.origin) return;
        let decoded;
        try { decoded = decode(message.data, message.link); } catch (_) { return; }
        window.dispatchEvent(new MessageEvent('message', {
          data: decoded.value,
          origin: String(message.origin),
          source: standInFor(message.link),
          ports: decoded.ports,
        }));
        break;
      }
      case 'port': {
        const entry = ports.get(String(message.port));
        if (!entry || entry.link !== message.link) return;
        let decoded;
        try { decoded = decode(message.data, message.link); } catch (_) { return; }
        entry.port.postMessage(decoded.value);
        break;
      }
      case 'closed':
        closedLinks.add(message.link);
        break;
      case 'backend': {
        // The popup moved to another process: drop its real window, keep the object.
        const entry = entries.get(message.link);
        if (entry && entry.state.native) {
          nativeToProxy.delete(entry.state.native);
          entry.state.native = null;
        }
        break;
      }
      case 'opener-remote':
        // This popup's opener moved to another process: `opener` is a stand-in now.
        openerLink = message.link;
        openerRemote = true;
        break;
    }
  });
})();
