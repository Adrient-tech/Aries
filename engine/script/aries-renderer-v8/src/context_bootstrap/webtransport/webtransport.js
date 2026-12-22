(function (native, global) {
  'use strict';
  // WebTransport over the native HTTP/3 client (see native.rs for the event
  // layout). `native` is never reachable from page script. Events are polled from
  // a timer that only runs while a session is open.
  if (!native('supported', 0)) return;
  const { Promise, Uint8Array, Float64Array, DataView, Object, Symbol, TypeError, RangeError, Map, WeakMap, Array, Set, JSON } = global;
  const setTimeoutRef = global.setTimeout.bind(global);
  const textDecoder = new global.TextDecoder();
  const now = () => (global.performance && typeof global.performance.now === 'function' ? global.performance.now() : 0);

  const domError = (name, message) => new global.DOMException(message, name);
  const wtError = (message, source, code) =>
    new global.WebTransportError(message, { source: source || 'session', streamErrorCode: code === undefined ? null : code });
  const noop = () => {};
  const handled = (promise) => { promise.catch(noop); return promise; };
  const deferred = () => {
    const d = {};
    d.promise = new Promise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
    return d;
  };

  // Native errors arrive as "Name|message".
  const call = (op, ...args) => {
    try {
      return native(op, ...args);
    } catch (error) {
      const match = /^([A-Za-z]+)\|([\s\S]*)$/.exec(String(error && error.message));
      if (!match) throw error;
      if (match[1] === 'TypeError') throw new TypeError(match[2]);
      if (match[1] === 'RangeError') throw new RangeError(match[2]);
      throw domError(match[1], match[2]);
    }
  };

  const copyBytes = (value) => {
    if (value instanceof global.ArrayBuffer) return new Uint8Array(value.slice(0));
    if (global.ArrayBuffer.isView(value)) {
      return new Uint8Array(value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength));
    }
    throw new TypeError('The chunk must be a BufferSource.');
  };

  class Reader {
    constructor(buffer) { this.view = new DataView(buffer); this.buffer = buffer; this.at = 0; }
    u8() { return this.view.getUint8(this.at++); }
    u32() { const v = this.view.getUint32(this.at, true); this.at += 4; return v; }
    i32() { const v = this.view.getInt32(this.at, true); this.at += 4; return v; }
    blob() {
      const length = this.u32();
      const out = new Uint8Array(this.buffer.slice(this.at, this.at + length));
      this.at += length;
      return out;
    }
    text() { return textDecoder.decode(this.blob()); }
  }

  const define = (name, value) => {
    Object.defineProperty(value.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(global, name, { value, writable: true, configurable: true, enumerable: false });
  };
  const method = (proto, name, fn) =>
    Object.defineProperty(proto, name, { value: fn, writable: true, configurable: true, enumerable: true });
  const accessor = (proto, name, get, set) =>
    Object.defineProperty(proto, name, { get, set, configurable: true, enumerable: true });

  // An existing native interface object keeps its identity; otherwise a fresh
  // class is defined. Instances are made with Object.create(proto).
  const interfaceOf = (name, parent) => {
    const existing = global[name];
    if (typeof existing === 'function') return { proto: existing.prototype, exists: true, ctor: existing };
    const ctor = function () { throw new TypeError('Illegal constructor'); };
    Object.defineProperty(ctor, 'name', { value: name, configurable: true });
    if (parent) {
      Object.setPrototypeOf(ctor.prototype, parent.prototype);
      Object.setPrototypeOf(ctor, parent);
    }
    define(name, ctor);
    return { proto: ctor.prototype, exists: false, ctor };
  };

  // ------------------------------------------------------------ shared state
  let clientId = 0;
  const sessions = new Map();          // native session id -> session state
  const owners = new WeakMap();        // WebTransport -> session state
  let pendingBytes = 0;                // received bytes waiting for the page to read them
  const PENDING_LIMIT = 16 * 1024 * 1024;
  let timer = false;
  let delay = 1;
  let requestId = 0;
  const nextRequest = () => (requestId = (requestId + 1) >>> 0 || 1);

  const ensureClient = () => clientId || (clientId = native('client', 0));

  function schedule(soon) {
    if (timer || sessions.size === 0) return;
    timer = true;
    if (soon) delay = 1;
    setTimeoutRef(pump, delay);
  }
  function pump() {
    timer = false;
    if (sessions.size === 0) return;
    let count = 0;
    if (pendingBytes <= PENDING_LIMIT) {
      try { count = dispatch(native('poll', clientId, 256)); } catch (error) { report(error); }
    }
    delay = count ? 1 : Math.min(delay * 2, 25);
    schedule();
  }
  const report = (error) => {
    if (typeof global.reportError === 'function') global.reportError(error);
  };

  // ------------------------------------------------------------ event dispatch
  function dispatch(buffer) {
    const reader = new Reader(buffer);
    const count = reader.u32();
    for (let index = 0; index < count; index++) {
      const kind = reader.u8();
      const id = reader.u32();
      const S = sessions.get(id);
      const event = readEvent(kind, reader);
      if (!S) continue;
      try { apply(S, kind, event); } catch (error) { report(error); }
    }
    return count;
  }

  function readEvent(kind, r) {
    switch (kind) {
      case 1: return { reliability: r.u8(), maxDatagramSize: r.u32(), protocol: r.text(), congestion: r.u8() };
      case 2: return { message: r.text() };
      case 3: return { code: r.u32(), reason: r.text(), clean: r.u8() === 1 };
      case 4: return { stream: r.u32(), bidirectional: r.u8() === 1 };
      case 5: return { request: r.u32(), stream: r.u32() };
      case 6: return { request: r.u32(), message: r.text() };
      case 7: return { stream: r.u32(), bytes: r.blob() };
      case 8: case 13: return { stream: r.u32() };
      case 9: case 10: return { stream: r.u32(), code: r.i32() };
      case 11: return { stream: r.u32(), request: r.u32() };
      case 12: return { stream: r.u32(), request: r.u32(), message: r.text() };
      case 14: return { bytes: r.blob() };
      case 15: return {};
      default: return {};
    }
  }

  function apply(S, kind, e) {
    switch (kind) {
      case 1: return onReady(S, e);
      case 2: return onFailed(S, e.message);
      case 3: return onClosed(S, e);
      case 4: return onIncoming(S, e);
      case 5: return onOpened(S, e);
      case 6: {
        const request = S.requests.get(e.request);
        S.requests.delete(e.request);
        if (request) request.reject(wtError(e.message, 'session'));
        return undefined;
      }
      case 7: return onData(S, e);
      case 8: { const st = S.streams.get(e.stream); if (st) { st.fin = true; flushStream(st); } return undefined; }
      case 9: return onRecvReset(S, e);
      case 10: return onSendStopped(S, e);
      case 11: return onWritten(S, e);
      case 12: return onWriteFailed(S, e);
      case 13: { const st = S.streams.get(e.stream); if (st && st.finishing) { st.finishing.resolve(); st.finishing = null; } return undefined; }
      case 14: return onDatagram(S, e.bytes);
      case 15: S.draining.resolve(undefined); return undefined;
      default: return undefined;
    }
  }

  // ------------------------------------------------------------ interfaces
  const bidiInterface = interfaceOf('WebTransportBidirectionalStream');
  const datagramsInterface = interfaceOf('WebTransportDatagramDuplexStream');

  function ReceiveStreamBase() { throw new TypeError('Illegal constructor'); }
  Object.defineProperty(ReceiveStreamBase, 'name', { value: 'WebTransportReceiveStream' });
  Object.setPrototypeOf(ReceiveStreamBase.prototype, global.ReadableStream.prototype);
  Object.setPrototypeOf(ReceiveStreamBase, global.ReadableStream);
  function SendStreamBase() { throw new TypeError('Illegal constructor'); }
  Object.defineProperty(SendStreamBase, 'name', { value: 'WebTransportSendStream' });
  Object.setPrototypeOf(SendStreamBase.prototype, global.WritableStream.prototype);
  Object.setPrototypeOf(SendStreamBase, global.WritableStream);
  function SendGroupBase() { throw new TypeError('Illegal constructor'); }
  Object.defineProperty(SendGroupBase, 'name', { value: 'WebTransportSendGroup' });

  const streamStates = new WeakMap();  // receive/send stream object -> stream state
  const bidiStates = new WeakMap();
  const groupStates = new WeakMap();
  const datagramStates = new WeakMap();

  // ------------------------------------------------------------ streams
  function newStreamState(S, id) {
    const st = {
      S, id, recvController: null, pending: [], pendingBytes: 0, fin: false, recvClosed: false,
      bytesReceived: 0, bytesRead: 0,
      writableController: null, writes: new Map(), finishing: null, sendClosed: false,
      bytesWritten: 0, bytesSent: 0, sendOrder: 0, sendGroup: null,
      readable: null, writable: null,
    };
    S.streams.set(id, st);
    return st;
  }

  function stopTrackingIfDone(st) {
    if (st.recvClosed && st.sendClosed) st.S.streams.delete(st.id);
  }

  function makeReceive(st) {
    const readable = new global.ReadableStream({
      start(controller) { st.recvController = controller; },
      pull() { flushStream(st); schedule(true); },
      cancel(reason) {
        st.recvClosed = true;
        dropPending(st);
        try { call('stop', clientId, st.S.id, st.id, errorCode(reason)); } catch (error) { /* already finished */ }
        stopTrackingIfDone(st);
      },
    });
    Object.setPrototypeOf(readable, ReceiveStreamBase.prototype);
    streamStates.set(readable, st);
    st.readable = readable;
    return readable;
  }

  function makeSend(st) {
    const writable = new global.WritableStream({
      start(controller) { st.writableController = controller; },
      write(chunk) {
        const bytes = copyBytes(chunk);
        return new Promise((resolve, reject) => {
          const request = nextRequest();
          st.writes.set(request, { resolve, reject, size: bytes.length });
          st.bytesWritten += bytes.length;
          if (st.sendGroup) st.sendGroup.bytesWritten += bytes.length;
          try { call('write', clientId, st.S.id, st.id, request, bytes); } catch (error) {
            st.writes.delete(request);
            reject(wtError(error.message, 'stream'));
            return;
          }
          schedule(true);
        });
      },
      close() {
        return new Promise((resolve, reject) => {
          st.finishing = { resolve, reject };
          try { call('finish', clientId, st.S.id, st.id); } catch (error) {
            st.finishing = null;
            reject(wtError(error.message, 'stream'));
            return;
          }
          st.sendClosed = true;
          schedule(true);
        });
      },
      abort(reason) {
        st.sendClosed = true;
        for (const pending of st.writes.values()) pending.reject(wtError('The stream was aborted.', 'stream', errorCode(reason)));
        st.writes.clear();
        try { call('reset', clientId, st.S.id, st.id, errorCode(reason)); } catch (error) { /* already finished */ }
        stopTrackingIfDone(st);
        return Promise.resolve();
      },
    });
    Object.setPrototypeOf(writable, SendStreamBase.prototype);
    streamStates.set(writable, st);
    st.writable = writable;
    return writable;
  }

  const errorCode = (reason) => {
    if (reason && typeof reason === 'object' && global.WebTransportError && reason instanceof global.WebTransportError) {
      const code = reason.streamErrorCode;
      if (typeof code === 'number') return code & 255;
    }
    return 0;
  };

  function dropPending(st) {
    pendingBytes -= st.pendingBytes;
    st.pending.length = 0;
    st.pendingBytes = 0;
  }

  function flushStream(st) {
    const controller = st.recvController;
    if (!controller || st.recvClosed) return;
    while (st.pending.length && controller.desiredSize > 0) {
      const chunk = st.pending.shift();
      st.pendingBytes -= chunk.length;
      pendingBytes -= chunk.length;
      st.bytesRead += chunk.length;
      controller.enqueue(chunk);
    }
    if (st.fin && !st.pending.length) {
      st.recvClosed = true;
      try { controller.close(); } catch (error) { /* already closed */ }
      stopTrackingIfDone(st);
    }
  }

  function onData(S, e) {
    const st = S.streams.get(e.stream);
    if (!st || st.recvClosed) return;
    st.bytesReceived += e.bytes.length;
    st.pending.push(e.bytes);
    st.pendingBytes += e.bytes.length;
    pendingBytes += e.bytes.length;
    flushStream(st);
  }

  function onRecvReset(S, e) {
    const st = S.streams.get(e.stream);
    if (!st || st.recvClosed) return;
    st.recvClosed = true;
    dropPending(st);
    try {
      st.recvController.error(wtError('The stream was reset by the peer.', 'stream', e.code < 0 ? undefined : e.code));
    } catch (error) { /* already errored */ }
    stopTrackingIfDone(st);
  }

  function failSend(st, error) {
    for (const pending of st.writes.values()) pending.reject(error);
    st.writes.clear();
    if (st.finishing) { st.finishing.reject(error); st.finishing = null; }
    if (!st.sendClosed || st.writableController) {
      try { st.writableController.error(error); } catch (e) { /* already errored */ }
    }
    st.sendClosed = true;
    stopTrackingIfDone(st);
  }

  function onSendStopped(S, e) {
    const st = S.streams.get(e.stream);
    if (!st || (st.sendClosed && !st.writes.size && !st.finishing)) return;
    failSend(st, wtError('The peer stopped reading the stream.', 'stream', e.code < 0 ? undefined : e.code));
  }

  function onWritten(S, e) {
    const st = S.streams.get(e.stream);
    if (!st) return;
    const pending = st.writes.get(e.request);
    if (!pending) return;
    st.writes.delete(e.request);
    st.bytesSent += pending.size;
    if (st.sendGroup) st.sendGroup.bytesSent += pending.size;
    pending.resolve();
  }

  function onWriteFailed(S, e) {
    const st = S.streams.get(e.stream);
    if (!st) return;
    const error = wtError(e.message, 'stream');
    const pending = st.writes.get(e.request);
    if (pending) { st.writes.delete(e.request); pending.reject(error); }
    else if (st.finishing) { st.finishing.reject(error); st.finishing = null; }
  }

  function newBidirectional(st) {
    const object = Object.create(bidiInterface.proto);
    bidiStates.set(object, { readable: makeReceive(st), writable: makeSend(st) });
    return object;
  }

  function onIncoming(S, e) {
    const st = newStreamState(S, e.stream);
    S.incomingStreams++;
    if (e.bidirectional) {
      S.incomingBidi.enqueue(newBidirectional(st));
    } else {
      st.sendClosed = true;
      S.incomingUni.enqueue(makeReceive(st));
    }
  }

  function onOpened(S, e) {
    const request = S.requests.get(e.request);
    S.requests.delete(e.request);
    if (!request) {
      try { call('reset', clientId, S.id, e.stream, 0); call('stop', clientId, S.id, e.stream, 0); } catch (error) { /* gone */ }
      return;
    }
    S.outgoingStreams++;
    const st = newStreamState(S, e.stream);
    st.sendOrder = request.sendOrder;
    st.sendGroup = request.sendGroup;
    if (request.bidirectional) {
      request.resolve(newBidirectional(st));
    } else {
      st.recvClosed = true;
      request.resolve(makeSend(st));
    }
  }

  // ------------------------------------------------------------ datagrams
  function onDatagram(S, bytes) {
    const dg = S.datagrams;
    if (!dg || !dg.readableController) return;
    const entry = { bytes, time: now() };
    dg.pending.push(entry);
    const limit = Math.max(dg.incomingHighWaterMark, 1);
    while (dg.pending.length > limit + 1) { dg.pending.shift(); dg.droppedIncoming++; }
    flushDatagrams(dg);
  }

  function flushDatagrams(dg) {
    const controller = dg.readableController;
    if (!controller) return;
    while (dg.pending.length && controller.desiredSize > 0) {
      const entry = dg.pending.shift();
      if (dg.incomingMaxAge !== null && now() - entry.time > dg.incomingMaxAge) { dg.droppedIncoming++; continue; }
      controller.enqueue(entry.bytes);
    }
  }

  function createDatagramReadable(dg) {
    return new global.ReadableStream({
      start(controller) { dg.readableController = controller; },
      pull() { flushDatagrams(dg); },
    }, { highWaterMark: Math.max(dg.incomingHighWaterMark, 1) });
  }

  function createDatagramWritable(dg, options) {
    const S = dg.S;
    const writable = new global.WritableStream({
      write(chunk) {
        if (S.state !== 'connected') return Promise.reject(domError('InvalidStateError', 'The session is not connected.'));
        const bytes = copyBytes(chunk);
        try { call('datagram', clientId, S.id, bytes); } catch (error) { return Promise.reject(error); }
        return undefined;
      },
    }, { highWaterMark: Math.max(dg.outgoingHighWaterMark, 1) });
    return writable;
  }

  // ------------------------------------------------------------ session lifecycle
  function onReady(S, e) {
    S.state = 'connected';
    S.reliability = e.reliability === 2 ? 'supported-with-unreliable' : (e.reliability === 1 ? 'reliable-only' : 'pending');
    S.maxDatagramSize = e.maxDatagramSize;
    S.protocol = e.protocol;
    S.congestionControl = ['default', 'throughput', 'low-latency'][e.congestion] || 'default';
    S.ready.resolve(undefined);
  }

  function endSession(S, error, closeInfo) {
    if (S.state === 'closed' || S.state === 'failed') return;
    S.state = error ? 'failed' : 'closed';
    sessions.delete(S.id);
    for (const request of S.requests.values()) request.reject(error || wtError('The session is closed.', 'session'));
    S.requests.clear();
    const streamError = error || wtError('The session is closed.', 'session');
    for (const st of S.streams.values()) {
      if (!st.recvClosed && st.recvController) {
        st.recvClosed = true;
        dropPending(st);
        try { st.recvController.error(streamError); } catch (e) { /* closed */ }
      }
      if (st.writableController && !st.sendClosed) failSend(st, streamError);
    }
    S.streams.clear();
    for (const controller of [S.incomingBidi, S.incomingUni, S.datagrams && S.datagrams.readableController]) {
      if (!controller) continue;
      try { if (error) controller.error(error); else controller.close(); } catch (e) { /* closed */ }
    }
    if (error) {
      S.ready.reject(error);
      S.closed.reject(error);
    } else {
      S.ready.reject(wtError('The session closed before it was established.', 'session'));
      S.closed.resolve(closeInfo);
    }
  }

  function onFailed(S, message) {
    endSession(S, wtError(message || 'Opening handshake failed.', 'session'));
  }

  function onClosed(S, e) {
    if (S.state === 'connecting') { onFailed(S, e.reason || 'Opening handshake failed.'); return; }
    if (e.clean) endSession(S, null, { closeCode: e.code, reason: e.reason });
    else endSession(S, wtError(e.reason || 'The connection was lost.', 'session'));
  }

  // ------------------------------------------------------------ WebTransport
  const hashesFrom = (options) => {
    const list = options && options.serverCertificateHashes;
    if (list === undefined || list === null) return new Uint8Array(0);
    const out = [];
    for (const item of list) {
      if (!item || typeof item !== 'object') throw new TypeError('serverCertificateHashes entries must be dictionaries.');
      const algorithm = item.algorithm === undefined ? undefined : String(item.algorithm);
      if (algorithm !== 'sha-256') throw domError('NotSupportedError', 'Only the sha-256 hash algorithm is supported.');
      if (item.value === undefined) throw new TypeError('serverCertificateHashes value is required.');
      const bytes = copyBytes(item.value);
      if (bytes.length !== 32) throw new TypeError('A sha-256 certificate hash must be 32 bytes.');
      out.push(bytes);
    }
    const all = new Uint8Array(out.length * 32);
    out.forEach((bytes, index) => all.set(bytes, index * 32));
    return all;
  };

  const enforceCount = (options, name) => {
    if (options && options[name] !== undefined && options[name] !== null) {
      const value = Number(options[name]);
      if (!(value >= 0 && value <= 65535) || Math.floor(value) !== value) {
        throw new TypeError(`${name} is out of range.`);
      }
    }
  };

  const stateOf = (object) => {
    const S = owners.get(object);
    if (!S) throw new TypeError('Illegal invocation');
    return S;
  };

  class WebTransport {
    constructor(url, options) {
      if (arguments.length < 1) throw new TypeError("Failed to construct 'WebTransport': 1 argument required, but only 0 present.");
      const input = String(url);
      if (options !== undefined && options !== null && typeof options !== 'object') {
        throw new TypeError("Failed to construct 'WebTransport': The provided value is not of type 'WebTransportOptions'.");
      }
      options = options || {};
      const congestion = options.congestionControl === undefined ? 'default' : String(options.congestionControl);
      if (!['default', 'throughput', 'low-latency'].includes(congestion)) {
        throw new TypeError(`The provided value '${congestion}' is not a valid enum value of type WebTransportCongestionControl.`);
      }
      enforceCount(options, 'anticipatedConcurrentIncomingUnidirectionalStreams');
      enforceCount(options, 'anticipatedConcurrentIncomingBidirectionalStreams');
      const hashes = hashesFrom(options);
      let protocols = [];
      if (options.protocols !== undefined && options.protocols !== null) {
        protocols = Array.from(options.protocols, String);
        const seen = new Set();
        for (const protocol of protocols) {
          if (!/^[\x20-\x21\x23-\x5b\x5d-\x7e]{1,512}$/.test(protocol) || seen.has(protocol)) {
            throw domError('SyntaxError', `Invalid or duplicate protocol '${protocol}'.`);
          }
          seen.add(protocol);
        }
      }
      const S = {
        id: 0, state: 'connecting', reliability: 'pending', congestionControl: 'default', maxDatagramSize: 0, protocol: '',
        ready: deferred(), closed: deferred(), draining: deferred(),
        streams: new Map(), requests: new Map(),
        incomingBidi: null, incomingUni: null, datagrams: null,
        incomingBidiStream: null, incomingUniStream: null,
        outgoingStreams: 0, incomingStreams: 0, minRtt: Infinity, groups: new Set(),
      };
      handled(S.ready.promise); handled(S.closed.promise); handled(S.draining.promise);
      owners.set(this, S);
      S.incomingBidiStream = new global.ReadableStream({ start(c) { S.incomingBidi = c; } });
      S.incomingUniStream = new global.ReadableStream({ start(c) { S.incomingUni = c; } });
      const dg = Object.create(datagramsInterface.proto);
      const dgState = {
        S, pending: [], readableController: null, droppedIncoming: 0,
        incomingHighWaterMark: 1, outgoingHighWaterMark: 1, incomingMaxAge: null, outgoingMaxAge: null,
        readable: null, writable: null,
      };
      datagramStates.set(dg, dgState);
      S.datagrams = dgState;
      S.datagramsObject = dg;
      dgState.readable = createDatagramReadable(dgState);

      const mode = congestion === 'throughput' ? 1 : (congestion === 'low-latency' ? 2 : 0);
      let id = 0;
      let failure = null;
      try {
        id = native('connect', ensureClient(), input, hashes, !!options.requireUnreliable, mode, JSON.stringify(protocols));
      } catch (error) {
        const match = /^([A-Za-z]+)\|([\s\S]*)$/.exec(String(error && error.message));
        if (match && match[1] === 'SyntaxError') throw domError('SyntaxError', match[2]);
        if (match && match[1] === 'TypeError') throw new TypeError(match[2]);
        failure = wtError(match ? match[2] : String(error && error.message), 'session');
      }
      if (failure) {
        endSession(S, failure);
        return;
      }
      S.id = id;
      sessions.set(id, S);
      schedule(true);
    }

    get ready() { return stateOf(this).ready.promise; }
    get closed() { return stateOf(this).closed.promise; }
    get draining() { return stateOf(this).draining.promise; }
    get reliability() { return stateOf(this).reliability; }
    get congestionControl() { return stateOf(this).congestionControl; }
    get protocol() { return stateOf(this).protocol; }
    get datagrams() { return stateOf(this).datagramsObject; }
    get incomingBidirectionalStreams() { return stateOf(this).incomingBidiStream; }
    get incomingUnidirectionalStreams() { return stateOf(this).incomingUniStream; }

    getStats() {
      let S;
      try { S = stateOf(this); } catch (error) { return Promise.reject(error); }
      const stats = {
        timestamp: now(), bytesSent: 0, packetsSent: 0, bytesLost: 0, packetsLost: 0,
        bytesReceived: 0, packetsReceived: 0, smoothedRtt: 0, rttVariation: 0, minRtt: 0,
        numOutgoingStreamsCreated: S.outgoingStreams, numIncomingStreamsCreated: S.incomingStreams,
        datagrams: { timestamp: now(), expiredOutgoing: 0, droppedIncoming: S.datagrams ? S.datagrams.droppedIncoming : 0, lostOutgoing: 0 },
        estimatedSendRate: null, atSendCapacity: false,
      };
      if (S.state === 'connected') {
        try {
          const v = new Float64Array(native('stats', clientId, S.id));
          stats.bytesSent = v[0]; stats.bytesReceived = v[1]; stats.packetsSent = v[2]; stats.packetsReceived = v[3];
          stats.packetsLost = v[4]; stats.bytesLost = v[5]; stats.smoothedRtt = v[6]; stats.minRtt = v[7]; stats.rttVariation = v[8];
          stats.estimatedSendRate = v[9] < 0 ? null : v[9];
          stats.datagrams.droppedIncoming += v[10];
          S.maxDatagramSize = v[13];
        } catch (error) { /* session ended meanwhile */ }
      }
      return Promise.resolve(stats);
    }

    createBidirectionalStream(options) { return openStream(this, true, options); }
    createUnidirectionalStream(options) { return openStream(this, false, options); }

    createSendGroup() {
      const S = stateOf(this);
      if (S.state === 'closed' || S.state === 'failed') throw domError('InvalidStateError', 'The session is closed.');
      const group = Object.create(SendGroupBase.prototype);
      groupStates.set(group, { S, object: group, bytesWritten: 0, bytesSent: 0 });
      S.groups.add(group);
      return group;
    }

    close(closeInfo) {
      const S = stateOf(this);
      if (S.state === 'closed' || S.state === 'failed') return;
      const info = closeInfo || {};
      const code = info.closeCode === undefined ? 0 : (Number(info.closeCode) >>> 0);
      const reason = info.reason === undefined ? '' : String(info.reason);
      if (S.state === 'connecting' && !S.id) return;
      try { native('closeSession', clientId, S.id, code, reason); } catch (error) { /* ended already */ }
      schedule(true);
    }
  }

  function openStream(wt, bidirectional, options) {
    let S;
    try { S = stateOf(wt); } catch (error) { return Promise.reject(error); }
    if (S.state !== 'connected') return Promise.reject(domError('InvalidStateError', 'The session is not connected.'));
    options = options || {};
    let sendGroup = null;
    if (options.sendGroup !== undefined && options.sendGroup !== null) {
      const group = groupStates.get(options.sendGroup);
      if (!group || group.S !== S) return Promise.reject(domError('InvalidStateError', 'The send group belongs to another session.'));
      sendGroup = group;
    }
    const sendOrder = clampOrder(options.sendOrder);
    const request = nextRequest();
    const d = deferred();
    d.bidirectional = bidirectional;
    d.sendOrder = sendOrder;
    d.sendGroup = sendGroup;
    S.requests.set(request, d);
    try { call('open', clientId, S.id, bidirectional, request, sendOrder); } catch (error) {
      S.requests.delete(request);
      return Promise.reject(error instanceof global.DOMException && error.name === 'QuotaExceededError' ? error : wtError(error.message, 'session'));
    }
    schedule(true);
    return d.promise;
  }

  const clampOrder = (value) => {
    const n = value === undefined ? 0 : Number(value);
    if (!Number.isFinite(n)) return 0;
    return Math.max(-2147483648, Math.min(2147483647, Math.trunc(n)));
  };

  // ------------------------------------------------------------ prototypes
  accessor(bidiInterface.proto, 'readable', function () { const s = bidiStates.get(this); if (!s) throw new TypeError('Illegal invocation'); return s.readable; });
  accessor(bidiInterface.proto, 'writable', function () { const s = bidiStates.get(this); if (!s) throw new TypeError('Illegal invocation'); return s.writable; });

  const dgOf = (object) => { const s = datagramStates.get(object); if (!s) throw new TypeError('Illegal invocation'); return s; };
  accessor(datagramsInterface.proto, 'readable', function () { return dgOf(this).readable; });
  accessor(datagramsInterface.proto, 'writable', function () {
    const dg = dgOf(this);
    return dg.writable || (dg.writable = createDatagramWritable(dg));
  });
  method(datagramsInterface.proto, 'createWritable', function (options) { return createDatagramWritable(dgOf(this), options); });
  accessor(datagramsInterface.proto, 'maxDatagramSize', function () { return dgOf(this).S.maxDatagramSize; });
  const ageProperty = (name) => accessor(datagramsInterface.proto, name,
    function () { return dgOf(this)[name]; },
    function (value) {
      const dg = dgOf(this);
      if (value === null || value === undefined) { dg[name] = null; return; }
      const n = Number(value);
      if (Number.isNaN(n) || n < 0) throw new RangeError(`${name} must be a non-negative number or null.`);
      dg[name] = n;
    });
  ageProperty('incomingMaxAge');
  ageProperty('outgoingMaxAge');
  const waterMarkProperty = (name) => accessor(datagramsInterface.proto, name,
    function () { return dgOf(this)[name]; },
    function (value) {
      const n = Number(value);
      if (Number.isNaN(n) || n < 0) throw new RangeError(`${name} must be a non-negative number.`);
      dgOf(this)[name] = n < 1 ? 1 : n;
    });
  waterMarkProperty('incomingHighWaterMark');
  waterMarkProperty('outgoingHighWaterMark');

  const streamOf = (object) => { const s = streamStates.get(object); if (!s) throw new TypeError('Illegal invocation'); return s; };
  method(ReceiveStreamBase.prototype, 'getStats', function () {
    const st = streamOf(this);
    return Promise.resolve({ timestamp: now(), bytesReceived: st.bytesReceived, bytesRead: st.bytesRead });
  });
  method(SendStreamBase.prototype, 'getStats', function () {
    const st = streamOf(this);
    return Promise.resolve({ timestamp: now(), bytesWritten: st.bytesWritten, bytesSent: st.bytesSent, bytesAcknowledged: st.bytesSent });
  });
  accessor(SendStreamBase.prototype, 'sendOrder',
    function () { return streamOf(this).sendOrder; },
    function (value) {
      const st = streamOf(this);
      st.sendOrder = clampOrder(value);
      try { call('order', clientId, st.S.id, st.id, st.sendOrder); } catch (error) { /* finished */ }
    });
  accessor(SendStreamBase.prototype, 'sendGroup',
    function () { const g = streamOf(this).sendGroup; return g ? g.object : null; },
    function (value) {
      const st = streamOf(this);
      if (value === null || value === undefined) { st.sendGroup = null; return; }
      const group = groupStates.get(value);
      if (!group || group.S !== st.S) throw domError('InvalidStateError', 'The send group belongs to another session.');
      st.sendGroup = group;
    });
  method(SendGroupBase.prototype, 'getStats', function () {
    const g = groupStates.get(this);
    if (!g) return Promise.reject(new TypeError('Illegal invocation'));
    return Promise.resolve({ bytesWritten: g.bytesWritten, bytesSent: g.bytesSent, bytesAcknowledged: g.bytesSent });
  });

  define('WebTransportReceiveStream', ReceiveStreamBase);
  define('WebTransportSendStream', SendStreamBase);
  define('WebTransportSendGroup', SendGroupBase);
  define('WebTransport', WebTransport);
  Object.defineProperty(WebTransport, 'length', { value: 1, configurable: true });

  // Sessions end with the document or worker.
  if (typeof global.addEventListener === 'function') {
    global.addEventListener('pagehide', () => {
      if (!clientId) return;
      try { native('closeClient', clientId); } catch (error) { /* gone */ }
      for (const S of [...sessions.values()]) {
        endSession(S, wtError('The document was unloaded.', 'session'));
      }
      clientId = 0;
    });
  }
})
