(function (native, global) {
  'use strict';
  // Encrypted Media Extensions on aries-eme (see mod.rs). `native` is never reachable from page script.
  const { Promise, Object, Symbol, TypeError, Map, WeakMap, Uint8Array, JSON } = global;
  const doc = global.document;
  const setTimeoutRef = global.setTimeout.bind(global);

  const domError = (name, message) => (name === 'TypeError' ? new TypeError(message) : new global.DOMException(message, name));
  const call = (op, ...args) => {
    try { return native(op, ...args); } catch (error) {
      const m = /^([A-Za-z]+)\|([\s\S]*)$/.exec(String(error && error.message));
      if (!m) throw error;
      throw domError(m[1], m[2]);
    }
  };
  const b64 = (bytes) => global.btoa(String.fromCharCode.apply(null, bytes));
  const unb64 = (text) => { const s = global.atob(text); const o = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) o[i] = s.charCodeAt(i); return o; };
  const copyBuffer = (value) => {
    if (value instanceof global.ArrayBuffer) return new Uint8Array(value.slice(0));
    if (global.ArrayBuffer.isView(value)) return new Uint8Array(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength));
    throw new TypeError('The argument must be a BufferSource.');
  };
  const sameBytes = (a, b) => a.length === b.length && a.every((v, i) => v === b[i]);
  const later = (fn) => setTimeoutRef(fn, 0);
  const report = (error) => { if (typeof global.reportError === 'function') global.reportError(error); };

  // Existing interface objects keep their identity; missing ones are defined here.
  const iface = (name, parentName) => {
    const existing = global[name];
    if (typeof existing === 'function') return existing.prototype;
    const ctor = function () { throw new TypeError('Illegal constructor'); };
    Object.defineProperty(ctor, 'name', { value: name, configurable: true });
    const parent = parentName && global[parentName];
    if (parent) { Object.setPrototypeOf(ctor.prototype, parent.prototype); Object.setPrototypeOf(ctor, parent); }
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(global, name, { value: ctor, writable: true, configurable: true, enumerable: false });
    return ctor.prototype;
  };
  const method = (proto, name, fn) => Object.defineProperty(proto, name, { value: fn, writable: true, configurable: true, enumerable: true });
  const getter = (proto, name, get) => Object.defineProperty(proto, name, { get, configurable: true, enumerable: true });

  const accessProto = iface('MediaKeySystemAccess');
  const keysProto = iface('MediaKeys');
  const sessionProto = iface('MediaKeySession', 'EventTarget');
  const statusProto = iface('MediaKeyStatusMap');
  const messageProto = iface('MediaKeyMessageEvent', 'Event');
  const encryptedProto = iface('MediaEncryptedEvent', 'Event');

  const slots = new WeakMap();
  const need = (object) => { const s = slots.get(object); if (!s) throw new TypeError('Illegal invocation'); return s; };

  const fire = (target, type, props, proto) => {
    const event = new global.Event(type);
    if (proto) Object.setPrototypeOf(event, proto);
    for (const key of Object.keys(props || {})) Object.defineProperty(event, key, { value: props[key], enumerable: true });
    target.dispatchEvent(event);
    return event;
  };
  const handlerAttribute = (proto, type) => {
    const store = new WeakMap();
    Object.defineProperty(proto, 'on' + type, {
      configurable: true, enumerable: true,
      get() { const e = store.get(this); return e ? e.handler : null; },
      set(handler) {
        let e = store.get(this);
        if (!e) { e = { handler: null }; store.set(this, e); this.addEventListener(type, (event) => { if (typeof e.handler === 'function') e.handler.call(this, event); }); }
        e.handler = typeof handler === 'function' ? handler : null;
      },
    });
  };
  handlerAttribute(sessionProto, 'keystatuseschange');
  handlerAttribute(sessionProto, 'message');

  // ------------------------------------------------------------ negotiation
  const mimeOf = (contentType) => String(contentType).split(';')[0].trim().toLowerCase();
  const typeSupported = (contentType) => {
    const ms = global.MediaSource;
    return !(ms && typeof ms.isTypeSupported === 'function') || ms.isTypeSupported(contentType);
  };

  function negotiate(caps, config) {
    const out = { label: config.label === undefined ? '' : String(config.label), initDataTypes: [], audioCapabilities: [], videoCapabilities: [], distinctiveIdentifier: 'not-allowed', persistentState: 'not-allowed', sessionTypes: ['temporary'] };
    if (config.distinctiveIdentifier === 'required' && !caps.distinctiveIdentifier) return null;
    if (config.persistentState === 'required' && !caps.persistentState) return null;
    const sessionTypes = config.sessionTypes === undefined ? ['temporary'] : Array.from(config.sessionTypes, String);
    if (sessionTypes.some((t) => !caps.sessionTypes.includes(t))) return null;
    out.sessionTypes = sessionTypes;
    if (sessionTypes.includes('persistent-license')) {
      if (config.persistentState === 'not-allowed' || !caps.persistentState) return null;
      out.persistentState = 'required';
    } else if (config.persistentState === 'required' && caps.persistentState) {
      out.persistentState = 'required';
    }
    const wantedInit = config.initDataTypes === undefined ? [] : Array.from(config.initDataTypes, String);
    out.initDataTypes = wantedInit.filter((t) => caps.initDataTypes.includes(t));
    if (wantedInit.length && !out.initDataTypes.length) return null;
    const pick = (list, mimes) => (list === undefined ? [] : Array.from(list)).filter((item) => {
      const robustness = item && item.robustness !== undefined ? String(item.robustness) : '';
      return item && mimes.includes(mimeOf(item.contentType)) && typeSupported(String(item.contentType)) &&
        (robustness === '' || caps.robustness.includes(robustness));
    }).map((item) => ({ contentType: String(item.contentType), robustness: item.robustness === undefined ? '' : String(item.robustness), encryptionScheme: item.encryptionScheme === undefined ? null : item.encryptionScheme }));
    const wantAudio = config.audioCapabilities !== undefined && config.audioCapabilities.length > 0;
    const wantVideo = config.videoCapabilities !== undefined && config.videoCapabilities.length > 0;
    if (!wantedInit.length && !wantAudio && !wantVideo) return null;
    out.audioCapabilities = pick(config.audioCapabilities, caps.audioMimeTypes);
    out.videoCapabilities = pick(config.videoCapabilities, caps.videoMimeTypes);
    if ((wantAudio && !out.audioCapabilities.length) || (wantVideo && !out.videoCapabilities.length)) return null;
    return out;
  }

  const requestAccess = function requestMediaKeySystemAccess(keySystem, supportedConfigurations) {
    if (arguments.length < 2) return Promise.reject(new TypeError("Failed to execute 'requestMediaKeySystemAccess' on 'Navigator': 2 arguments required, but only " + arguments.length + ' present.'));
    const name = String(keySystem);
    let configs;
    try { configs = Array.from(supportedConfigurations); } catch (error) { return Promise.reject(new TypeError('The configurations must be a sequence.')); }
    if (!name) return Promise.reject(new TypeError('The key system is empty.'));
    if (!configs.length) return Promise.reject(new TypeError('The configuration sequence is empty.'));
    const raw = native('capabilities', name);
    if (raw === false) return Promise.reject(new global.DOMException(`The key system ${name} is not supported. Clear Key (org.w3.clearkey) is available; Widevine needs a licensed CDM module.`, 'NotSupportedError'));
    const caps = JSON.parse(raw);
    for (const config of configs) {
      const accepted = config && typeof config === 'object' ? negotiate(caps, config) : null;
      if (accepted) {
        const access = Object.create(accessProto);
        slots.set(access, { keySystem: name, configuration: accepted });
        return Promise.resolve(access);
      }
    }
    return Promise.reject(new global.DOMException('None of the requested configurations is supported.', 'NotSupportedError'));
  };
  Object.defineProperty(requestAccess, 'length', { value: 2, configurable: true });
  const nav = global.navigator && (global.Navigator ? global.Navigator.prototype : Object.getPrototypeOf(global.navigator));
  if (nav) Object.defineProperty(nav, 'requestMediaKeySystemAccess', { value: requestAccess, writable: true, configurable: true, enumerable: true });

  // MediaCapabilities.decodingInfo() with a keySystemConfiguration answers
  // through the same key systems as requestMediaKeySystemAccess and hands
  // back the MediaKeySystemAccess (shaka-player and dash.js use it directly).
  // Widevine and other licensed systems stay unsupported until a CDM module
  // is registered.
  const MediaCapabilities = global.MediaCapabilities;
  const originalDecodingInfo = MediaCapabilities && MediaCapabilities.prototype.decodingInfo;
  if (typeof originalDecodingInfo === 'function') {
    const decodingInfo = function decodingInfo(configuration) {
      const pending = originalDecodingInfo.apply(this, arguments);
      const keySystem = configuration && configuration.keySystemConfiguration;
      if (!keySystem) return pending;
      const self = this;
      return pending.then((info) => {
        const media = {};
        for (const key of Object.keys(configuration)) if (key !== 'keySystemConfiguration') media[key] = configuration[key];
        return originalDecodingInfo.call(self, media).then((plain) => {
          const track = (kind) => {
            const entry = configuration[kind];
            if (!entry) return [];
            const wanted = keySystem[kind] || {};
            return [{ contentType: entry.contentType, robustness: wanted.robustness || '', encryptionScheme: wanted.encryptionScheme === undefined ? null : wanted.encryptionScheme }];
          };
          const request = {
            initDataTypes: keySystem.initDataType ? [String(keySystem.initDataType)] : [],
            distinctiveIdentifier: keySystem.distinctiveIdentifier || 'optional',
            persistentState: keySystem.persistentState || 'optional',
            sessionTypes: keySystem.sessionTypes === undefined ? undefined : Array.from(keySystem.sessionTypes, String),
            audioCapabilities: track('audio'),
            videoCapabilities: track('video'),
          };
          const answer = (access) => ({
            powerEfficient: !!(access && plain.supported && plain.powerEfficient),
            smooth: !!(access && plain.supported && plain.smooth),
            supported: !!(access && plain.supported),
            configuration: info.configuration,
            keySystemAccess: access || null,
          });
          if (!plain.supported) return answer(null);
          return requestAccess(String(keySystem.keySystem), [request]).then(answer, () => answer(null));
        });
      });
    };
    Object.defineProperty(decodingInfo, 'length', { value: 1, configurable: true });
    Object.defineProperty(MediaCapabilities.prototype, 'decodingInfo', { value: decodingInfo, writable: true, configurable: true, enumerable: true });
  }

  getter(accessProto, 'keySystem', function () { return need(this).keySystem; });
  method(accessProto, 'getConfiguration', function getConfiguration() { return JSON.parse(JSON.stringify(need(this).configuration)); });
  method(accessProto, 'createMediaKeys', function createMediaKeys() {
    try {
      const access = need(this);
      const keys = Object.create(keysProto);
      slots.set(keys, { keySystem: access.keySystem, cdm: call('createCdm', access.keySystem), sessionTypes: access.configuration.sessionTypes, sessions: new Set(), decryptor: 0 });
      active = true;
      return Promise.resolve(keys);
    } catch (error) { return Promise.reject(error); }
  });

  // ------------------------------------------------------------ MediaKeys, sessions
  const waitingBuffers = new Set();
  function keysChanged() { for (const state of [...waitingBuffers]) drain(state); }

  method(keysProto, 'setServerCertificate', function setServerCertificate(certificate) {
    try { const k = need(this); return Promise.resolve(call('serverCertificate', k.cdm, copyBuffer(certificate))); } catch (error) { return Promise.reject(error); }
  });
  method(keysProto, 'getStatusForPolicy', function getStatusForPolicy() { return Promise.resolve('usable'); });
  method(keysProto, 'createSession', function createSession(sessionType) {
    const k = need(this);
    const type = sessionType === undefined ? 'temporary' : String(sessionType);
    if (!k.sessionTypes.includes(type)) throw new global.DOMException('The session type is not supported by this MediaKeys.', 'NotSupportedError');
    const session = new global.EventTarget();
    Object.setPrototypeOf(session, sessionProto);
    const closed = {}; closed.promise = new Promise((resolve) => { closed.resolve = resolve; });
    const statusMap = Object.create(statusProto);
    const s = { keys: k, native: call('createSession', k.cdm, type), id: '', type, closed, statuses: [], expiration: NaN, started: false, done: false, statusMap };
    slots.set(session, s); slots.set(statusMap, s);
    k.sessions.add(s);
    return session;
  });

  function applyUpdate(session, s, info) {
    s.statuses = info.statuses.map((x) => ({ kid: unb64(x.kid), status: x.status }));
    s.expiration = info.expiration === null || info.expiration === undefined ? NaN : info.expiration;
    for (const m of info.messages) {
      const payload = unb64(m.payload);
      later(() => fire(session, 'message', { messageType: m.type, message: payload.buffer }, messageProto));
    }
    if (info.changed) { later(() => fire(session, 'keystatuseschange')); keysChanged(); }
  }

  getter(sessionProto, 'sessionId', function () { return need(this).id; });
  getter(sessionProto, 'expiration', function () { return need(this).expiration; });
  getter(sessionProto, 'closed', function () { return need(this).closed.promise; });
  getter(sessionProto, 'keyStatuses', function () { return need(this).statusMap; });
  method(sessionProto, 'generateRequest', function generateRequest(initDataType, initData) {
    try {
      const s = need(this);
      if (s.done) throw new global.DOMException('The session is closed.', 'InvalidStateError');
      if (s.started) throw new global.DOMException('generateRequest was already called.', 'InvalidStateError');
      const bytes = copyBuffer(initData);
      if (!bytes.length) throw new TypeError('The init data is empty.');
      const messages = JSON.parse(call('generate', s.native, String(initDataType), bytes));
      s.started = true;
      s.id = call('sessionId', s.native);
      for (const m of messages) {
        const payload = unb64(m.payload);
        later(() => fire(this, 'message', { messageType: m.type, message: payload.buffer }, messageProto));
      }
      return Promise.resolve();
    } catch (error) { return Promise.reject(error); }
  });
  method(sessionProto, 'load', function load(sessionId) {
    try {
      const s = need(this);
      if (s.done) throw new global.DOMException('The session is closed.', 'InvalidStateError');
      if (s.started) throw new global.DOMException('The session is already in use.', 'InvalidStateError');
      if (s.type !== 'persistent-license') throw new TypeError('Only persistent-license sessions can be loaded.');
      const id = String(sessionId);
      if (!id) throw new TypeError('The session id is empty.');
      const found = call('load', s.native, id);
      if (!found) return Promise.resolve(false);
      s.started = true;
      s.id = call('sessionId', s.native);
      s.statuses = JSON.parse(call('statuses', s.native)).map((x) => ({ kid: unb64(x.kid), status: x.status }));
      later(() => fire(this, 'keystatuseschange'));
      keysChanged();
      return Promise.resolve(true);
    } catch (error) { return Promise.reject(error); }
  });
  method(sessionProto, 'update', function update(response) {
    try {
      const s = need(this);
      if (s.done || !s.started) throw new global.DOMException('The session is not active.', 'InvalidStateError');
      applyUpdate(this, s, JSON.parse(call('update', s.native, copyBuffer(response))));
      return Promise.resolve();
    } catch (error) { return Promise.reject(error); }
  });
  method(sessionProto, 'close', function close() {
    try {
      const s = need(this);
      if (!s.done) {
        s.done = true; s.statuses = [];
        s.keys.sessions.delete(s);
        call('close', s.native);
        s.closed.resolve('closed-by-application');
      }
      return Promise.resolve();
    } catch (error) { return Promise.reject(error); }
  });
  method(sessionProto, 'remove', function remove() {
    try {
      const s = need(this);
      if (s.done || !s.started) throw new global.DOMException('The session is not active.', 'InvalidStateError');
      applyUpdate(this, s, JSON.parse(call('remove', s.native)));
      return Promise.resolve();
    } catch (error) { return Promise.reject(error); }
  });

  const entriesOf = (map) => need(map).statuses;
  const find = (map, kid) => { const bytes = copyBuffer(kid); return entriesOf(map).find((e) => sameBytes(e.kid, bytes)); };
  getter(statusProto, 'size', function () { return entriesOf(this).length; });
  method(statusProto, 'has', function has(kid) { return !!find(this, kid); });
  method(statusProto, 'get', function get(kid) { const e = find(this, kid); return e ? e.status : undefined; });
  method(statusProto, 'keys', function* keys() { for (const e of entriesOf(this)) yield e.kid.buffer.slice(0); });
  method(statusProto, 'values', function* values() { for (const e of entriesOf(this)) yield e.status; });
  method(statusProto, 'entries', function* entries() { for (const e of entriesOf(this)) yield [e.kid.buffer.slice(0), e.status]; });
  method(statusProto, 'forEach', function forEach(callback, thisArg) { for (const e of entriesOf(this)) callback.call(thisArg, e.status, e.kid.buffer.slice(0), this); });
  Object.defineProperty(statusProto, Symbol.iterator, { value: statusProto.entries, writable: true, configurable: true });

  // ------------------------------------------------------------ HTMLMediaElement
  const mediaKeysOf = new WeakMap();   // element -> MediaKeys
  const Media = global.HTMLMediaElement && global.HTMLMediaElement.prototype;
  let active = false;
  if (Media) {
    getter(Media, 'mediaKeys', function () { return mediaKeysOf.get(this) || null; });
    method(Media, 'setMediaKeys', function setMediaKeys(mediaKeys) {
      if (mediaKeys !== null && !slots.has(mediaKeys)) return Promise.reject(new TypeError("Failed to execute 'setMediaKeys' on 'HTMLMediaElement': parameter 1 is not of type 'MediaKeys'."));
      if (mediaKeys === null) mediaKeysOf.delete(this); else { mediaKeysOf.set(this, mediaKeys); need(mediaKeys).decryptor = need(mediaKeys).decryptor || call('decryptor'); }
      return Promise.resolve();
    });
    for (const type of ['encrypted', 'waitingforkey']) if (!(('on' + type) in Media)) handlerAttribute(Media, type);
  }

  // ------------------------------------------------------------ SourceBuffer decryption
  const blobSources = new Map();     // object URL -> MediaSource
  if (global.URL && typeof global.URL.createObjectURL === 'function' && global.MediaSource) {
    const original = global.URL.createObjectURL;
    Object.defineProperty(global.URL, 'createObjectURL', {
      value: function createObjectURL(object) {
        const url = original.apply(this, arguments);
        if (object instanceof global.MediaSource) blobSources.set(url, object);
        return url;
      }, writable: true, configurable: true, enumerable: true,
    });
  }
  const bufferStates = new WeakMap();  // SourceBuffer -> { queue, element }
  const announced = new Set();

  function elementFor(buffer) {
    if (!doc) return null;
    for (const element of doc.querySelectorAll('video, audio')) {
      const source = blobSources.get(element.currentSrc || element.src);
      if (!source) continue;
      for (let i = 0; i < source.sourceBuffers.length; i++) if (source.sourceBuffers[i] === buffer) return element;
    }
    return null;
  }

  function parse(packed) {
    const view = new global.DataView(packed);
    let at = 0;
    const read = () => { const n = view.getUint32(at, true); at += 4; return n; };
    const blob = () => { const n = read(); const out = new Uint8Array(packed.slice(at, at + n)); at += n; return out; };
    const list = () => { const n = read(); const out = []; for (let i = 0; i < n; i++) out.push(blob()); return out; };
    const missing = list(); const keyIds = list();
    const initCount = read(); const initData = [];
    for (let i = 0; i < initCount; i++) { const type = new global.TextDecoder().decode(blob()); initData.push({ type, data: blob() }); }
    const decrypted = read();
    // A view, not a copy: the decrypted segment is appended straight from it.
    return { missing, keyIds, initData, decrypted, data: new Uint8Array(packed, at) };
  }

  // Decryption runs on the native decrypt thread (`processAsync`); the page
  // thread only queues the segment (no copy: the job keeps the buffer's
  // backing store) and appends the result when it is ready.
  function announce(state, result) {
    for (const item of result.initData) {
      const id = item.type + ':' + b64(item.data);
      if (!announced.has(id)) {
        announced.add(id);
        later(() => fire(state.element, 'encrypted', { initDataType: item.type, initData: item.data.buffer }, encryptedProto));
      }
    }
  }

  function decrypt(state, keys, bytes, done) {
    let job;
    try { job = call('processAsync', state.decryptor, need(keys).cdm, bytes); } catch (error) { done(error, null); return; }
    let wait = 0;
    const check = () => {
      let packed;
      try { packed = call('takeResult', job); } catch (error) { done(error, null); return; }
      if (packed === undefined) {
        // Short waits first (one segment decrypts in a few ms), then 4 ms.
        setTimeoutRef(check, wait < 8 ? 0 : 4);
        wait++;
        return;
      }
      let result;
      try { result = parse(packed); } catch (error) { done(error, null); return; }
      announce(state, result);
      done(null, result);
    };
    setTimeoutRef(check, 0);
  }

  let nativeUpdating = null;
  const appendFailed = (buffer) => {
    for (const type of ['error', 'updateend']) {
      try { buffer.dispatchEvent(new global.Event(type)); } catch (error) { report(error); }
    }
  };

  function drain(state) {
    if (state.busy) return;
    const head = state.queue[0];
    if (!head) { waitingBuffers.delete(state); return; }
    if (nativeUpdating && nativeUpdating.call(head.buffer)) {
      // The previous real append still runs; continue after it ends.
      if (!state.listening) {
        state.listening = true;
        head.buffer.addEventListener('updateend', () => { state.listening = false; drain(state); }, { once: true });
      }
      return;
    }
    const keys = mediaKeysOf.get(state.element);
    if (!keys) {
      state.queue.shift();
      try { head.original.call(head.buffer, head.bytes); } catch (error) { report(error); appendFailed(head.buffer); }
      drain(state);
      return;
    }
    state.busy = true;
    decrypt(state, keys, head.bytes, (error, result) => {
      state.busy = false;
      if (error) {
        report(error);
        state.queue.shift();
        appendFailed(head.buffer);
        drain(state);
        return;
      }
      if (result.missing.length) {
        // Waits for the license; `keysChanged` drains again.
        if (!head.waited) { head.waited = true; fire(state.element, 'waitingforkey'); }
        waitingBuffers.add(state);
        return;
      }
      state.queue.shift();
      try { head.original.call(head.buffer, result.data); } catch (error) { report(error); appendFailed(head.buffer); }
      drain(state);
    });
  }

  const SourceBuffer = global.SourceBuffer && global.SourceBuffer.prototype;
  if (SourceBuffer && typeof SourceBuffer.appendBuffer === 'function') {
    const original = SourceBuffer.appendBuffer;
    // While a segment is being decrypted the buffer reports `updating`, so
    // players wait for its `updateend` as they do for any append.
    const updating = Object.getOwnPropertyDescriptor(SourceBuffer, 'updating');
    if (updating && typeof updating.get === 'function') {
      nativeUpdating = updating.get;
      Object.defineProperty(SourceBuffer, 'updating', {
        get() { const state = bufferStates.get(this); return (!!state && state.queue.length > 0) || nativeUpdating.call(this); },
        configurable: true, enumerable: updating.enumerable,
      });
    }
    Object.defineProperty(SourceBuffer, 'appendBuffer', {
      value: function appendBuffer(data) {
        if (!active) return original.call(this, data);
        const element = elementFor(this);
        const keys = element && mediaKeysOf.get(element);
        if (!keys) return original.call(this, data);
        if (!(data instanceof global.ArrayBuffer) && !global.ArrayBuffer.isView(data)) {
          throw new TypeError("Failed to execute 'appendBuffer' on 'SourceBuffer': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
        }
        let state = bufferStates.get(this);
        if (!state) { state = { queue: [], element, decryptor: call('decryptor'), busy: false, listening: false }; bufferStates.set(this, state); }
        state.element = element;
        state.queue.push({ buffer: this, bytes: data, original, waited: false });
        drain(state);
        return undefined;
      }, writable: true, configurable: true, enumerable: true,
    });
    Object.defineProperty(SourceBuffer.appendBuffer, 'length', { value: 1, configurable: true });
  }
})
