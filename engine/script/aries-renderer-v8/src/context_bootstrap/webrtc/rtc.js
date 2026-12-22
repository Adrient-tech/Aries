// Aries WebRTC: RTCPeerConnection, RTCDataChannel, RTCRtpSender, RTCRtpReceiver,
// RTCRtpTransceiver, RTCTrackEvent, backed by aries-webrtc through `bridge`.
// Evaluated once per window realm by media_capture/mod.rs (after media_capture.js).
(function (bridge, global) {
  "use strict";

  const rt = bridge.rt;
  const PromiseCtor = global.Promise;
  const WeakMapCtor = global.WeakMap;
  const DOMExceptionCtor = global.DOMException;
  const EventTargetCtor = global.EventTarget;
  const EventCtor = global.Event;

  const priv = new WeakMapCtor(); // instance -> internal state

  function define(target, name, value) {
    Object.defineProperty(target, name, { value, writable: true, configurable: true, enumerable: false });
  }

  function defineGetter(proto, name, getter) {
    Object.defineProperty(proto, name, { get: getter, configurable: true, enumerable: true });
  }

  function defineEventHandlers(proto, names) {
    for (const name of names) {
      Object.defineProperty(proto, "on" + name, {
        configurable: true,
        enumerable: true,
        get() { const st = priv.get(this); return st.handlers[name] || null; },
        set(fn) { const st = priv.get(this); st.handlers[name] = typeof fn === "function" ? fn : null; },
      });
    }
  }

  function wireHandlers(target, names) {
    const st = priv.get(target);
    st.handlers = {};
    for (const name of names) {
      target.addEventListener(name, function (event) {
        const handler = st.handlers[name];
        if (typeof handler === "function") handler.call(target, event);
      });
    }
  }

  function fire(target, type, props) {
    const event = new EventCtor(type);
    if (props) for (const key of Object.keys(props)) Object.defineProperty(event, key, { value: props[key], enumerable: true });
    target.dispatchEvent(event);
  }

  // ---------------------------------------------------------------- bytes
  function toBase64(bytes) {
    let text = "";
    for (let i = 0; i < bytes.length; i += 0x8000) {
      text += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    }
    return global.btoa(text);
  }

  function fromBase64(encoded) {
    const text = global.atob(encoded);
    const bytes = new Uint8Array(text.length);
    for (let i = 0; i < text.length; i++) bytes[i] = text.charCodeAt(i);
    return bytes;
  }

  // --------------------------------------------------------- RTCDataChannel
  const CHANNEL_EVENTS = ["open", "message", "close", "closing", "error", "bufferedamountlow"];

  class RTCDataChannel extends EventTargetCtor {
    constructor() {
      super();
      throw new TypeError("Illegal constructor");
    }
  }

  function createChannel(dcId, info) {
    // EventTarget state comes from the native constructor; newTarget gives the right prototype.
    const base = Reflect.construct(EventTargetCtor, [], RTCDataChannel);
    // Native identity, so RTCDataChannelEvent and other native APIs accept it.
    if (typeof bridge.brandNative === "function") bridge.brandNative(base, "RTCDataChannel");
    priv.set(base, {
      dcId, info, readyState: "connecting", binaryType: "blob", lowThreshold: 0, handlers: {},
    });
    wireHandlers(base, CHANNEL_EVENTS);
    rt.listen("dc:" + dcId, function (event) { onChannelEvent(base, event); });
    return base;
  }

  function onChannelEvent(channel, event) {
    const st = priv.get(channel);
    switch (event.type) {
      case "dc-open":
        if (st.readyState === "connecting") { st.readyState = "open"; fire(channel, "open"); }
        break;
      case "dc-message": {
        if (st.readyState !== "open") break;
        let data;
        if (event.text !== undefined) data = event.text;
        else {
          const bytes = fromBase64(event.binary);
          data = st.binaryType === "arraybuffer"
            ? bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength)
            : new global.Blob([bytes]);
        }
        let message;
        try {
          message = new global.MessageEvent("message", { data, origin: "" });
        } catch (e) {
          message = new EventCtor("message");
          Object.defineProperty(message, "data", { value: data, enumerable: true });
        }
        channel.dispatchEvent(message);
        break;
      }
      case "dc-error":
        fire(channel, "error");
        break;
      case "dc-bufferedlow":
        fire(channel, "bufferedamountlow");
        break;
      case "dc-close":
        if (st.readyState !== "closed") {
          st.readyState = "closed";
          fire(channel, "close");
        }
        rt.unlisten("dc:" + st.dcId);
        break;
    }
  }

  const channelProps = {
    label: (st) => st.info.label,
    ordered: (st) => st.info.ordered,
    maxPacketLifeTime: (st) => st.info.maxPacketLifeTime === 0 ? null : (st.info.maxPacketLifeTime ?? null),
    maxRetransmits: (st) => st.info.maxRetransmits === 0 ? null : (st.info.maxRetransmits ?? null),
    protocol: (st) => st.info.protocol || "",
    negotiated: (st) => !!st.info.negotiated,
    id: (st) => (st.info.id === undefined ? null : st.info.id),
    readyState: (st) => st.readyState,
  };
  for (const name of Object.keys(channelProps)) {
    defineGetter(RTCDataChannel.prototype, name, function () {
      return channelProps[name](priv.get(this));
    });
  }
  defineGetter(RTCDataChannel.prototype, "bufferedAmount", function () {
    const st = priv.get(this);
    if (st.readyState !== "open") return 0;
    try { return rt.call("dc.bufferedAmount", { dc: st.dcId }); } catch (e) { return 0; }
  });
  Object.defineProperty(RTCDataChannel.prototype, "bufferedAmountLowThreshold", {
    configurable: true, enumerable: true,
    get() { return priv.get(this).lowThreshold; },
    set(value) {
      const st = priv.get(this);
      st.lowThreshold = Number(value) >>> 0;
      try { rt.call("dc.setLowThreshold", { dc: st.dcId, threshold: st.lowThreshold }); } catch (e) { /* not open yet */ }
    },
  });
  Object.defineProperty(RTCDataChannel.prototype, "binaryType", {
    configurable: true, enumerable: true,
    get() { return priv.get(this).binaryType; },
    set(value) {
      if (value !== "blob" && value !== "arraybuffer") throw new TypeError("Invalid binaryType");
      priv.get(this).binaryType = value;
    },
  });
  defineEventHandlers(RTCDataChannel.prototype, CHANNEL_EVENTS);

  define(RTCDataChannel.prototype, "send", function send(data) {
    const st = priv.get(this);
    if (st.readyState !== "open") {
      throw new DOMExceptionCtor("RTCDataChannel.readyState is not 'open'", "InvalidStateError");
    }
    if (typeof data === "string") {
      rt.call("dc.send", { dc: st.dcId, text: data });
    } else if (data instanceof ArrayBuffer) {
      rt.call("dc.send", { dc: st.dcId, binary: toBase64(new Uint8Array(data)) });
    } else if (ArrayBuffer.isView(data)) {
      rt.call("dc.send", { dc: st.dcId, binary: toBase64(new Uint8Array(data.buffer, data.byteOffset, data.byteLength)) });
    } else if (global.Blob && data instanceof global.Blob) {
      const dcId = st.dcId;
      data.arrayBuffer().then(function (buffer) {
        rt.call("dc.send", { dc: dcId, binary: toBase64(new Uint8Array(buffer)) });
      });
    } else {
      rt.call("dc.send", { dc: st.dcId, text: String(data) });
    }
  });

  define(RTCDataChannel.prototype, "close", function close() {
    const st = priv.get(this);
    if (st.readyState === "closing" || st.readyState === "closed") return;
    const wasConnecting = st.readyState === "connecting";
    st.readyState = wasConnecting ? "closed" : "closing";
    if (!wasConnecting) fire(this, "closing");
    try { rt.call("dc.close", { dc: st.dcId }); } catch (e) { /* peer already closed */ }
  });

  // ------------------------------------------------- sender / receiver / transceiver
  class RTCRtpSender {
    constructor() { throw new TypeError("Illegal constructor"); }
  }
  class RTCRtpReceiver {
    constructor() { throw new TypeError("Illegal constructor"); }
  }
  class RTCRtpTransceiver {
    constructor() { throw new TypeError("Illegal constructor"); }
  }

  // Video codecs come from the native build (which encoders and decoders exist);
  // audio is Opus, PCMU and PCMA both ways.
  const VIDEO_CODEC_TABLE = {
    "video/H264": [
      { mimeType: "video/H264", clockRate: 90000, sdpFmtpLine: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f" },
      { mimeType: "video/H264", clockRate: 90000, sdpFmtpLine: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f" },
    ],
    "video/VP8": [{ mimeType: "video/VP8", clockRate: 90000 }],
    "video/VP9": [{ mimeType: "video/VP9", clockRate: 90000, sdpFmtpLine: "profile-id=0" }],
    "video/AV1": [{ mimeType: "video/AV1", clockRate: 90000, sdpFmtpLine: "level-idx=5;profile=0;tier=0" }],
  };
  const nativeCapabilities = rt.call("rtc.capabilities", {});
  const videoCodecs = (mimes) => mimes.flatMap((mime) => VIDEO_CODEC_TABLE[mime] || []);
  const AUDIO_CODECS = [
    { mimeType: "audio/opus", clockRate: 48000, channels: 2, sdpFmtpLine: "minptime=10;useinbandfec=1" },
    { mimeType: "audio/PCMU", clockRate: 8000, channels: 1 },
    { mimeType: "audio/PCMA", clockRate: 8000, channels: 1 },
  ];
  const SEND_CODECS = { video: videoCodecs(nativeCapabilities.sendVideo), audio: AUDIO_CODECS };
  const RECEIVE_CODECS = { video: videoCodecs(nativeCapabilities.receiveVideo), audio: AUDIO_CODECS };
  // WebIDL static operation `getCapabilities(DOMString kind)`: one required
  // argument, DOMString conversion (a template literal throws on symbols and
  // uses the "string" hint), fresh dictionaries built with data properties so
  // inherited setters never run, and not a constructor (method syntax).
  function capabilities(table, kind) {
    if (kind !== "audio" && kind !== "video") return null;
    return { codecs: table[kind].map((c) => ({ ...c })), headerExtensions: [] };
  }
  const capabilityStatics = {
    sender: {
      getCapabilities(kind) {
        if (arguments.length < 1) throw new TypeError("Failed to execute 'getCapabilities': 1 argument required.");
        return capabilities(SEND_CODECS, `${kind}`);
      },
    },
    receiver: {
      getCapabilities(kind) {
        if (arguments.length < 1) throw new TypeError("Failed to execute 'getCapabilities': 1 argument required.");
        return capabilities(RECEIVE_CODECS, `${kind}`);
      },
    },
  };
  Object.defineProperty(RTCRtpSender, "getCapabilities", {
    value: capabilityStatics.sender.getCapabilities, writable: true, configurable: true, enumerable: true,
  });
  Object.defineProperty(RTCRtpReceiver, "getCapabilities", {
    value: capabilityStatics.receiver.getCapabilities, writable: true, configurable: true, enumerable: true,
  });

  // Senders and receivers keep a back-reference to the connection state `pc`.
  function makeSender(pcState, kind, senderId, track) {
    const sender = Object.create(RTCRtpSender.prototype);
    if (typeof bridge.brandNative === "function") bridge.brandNative(sender, "RTCRtpSender");
    priv.set(sender, {
      pc: pcState, kind, senderId, track: track || null,
      encoding: { active: true }, streams: [],
    });
    return sender;
  }
  function makeReceiver(pcState, kind, track) {
    const receiver = Object.create(RTCRtpReceiver.prototype);
    if (typeof bridge.brandNative === "function") bridge.brandNative(receiver, "RTCRtpReceiver");
    priv.set(receiver, { pc: pcState, kind, track: track || null });
    return receiver;
  }

  defineGetter(RTCRtpSender.prototype, "track", function () { return priv.get(this).track; });
  defineGetter(RTCRtpSender.prototype, "transport", function () { return pcTransports(priv.get(this).pc).dtls; });
  defineGetter(RTCRtpSender.prototype, "dtmf", function () { return null; });
  define(RTCRtpSender.prototype, "replaceTrack", function replaceTrack(track) {
    const st = priv.get(this);
    try {
      if (st.senderId === null) {
        st.track = track || null;
        return PromiseCtor.resolve();
      }
      const trackId = track ? bridge.trackId(track) : 0;
      if (track && !trackId) throw new DOMExceptionCtor("The track cannot be sent", "InvalidModificationError");
      rt.call("pc.replaceTrack", { id: st.pc.id, sender: st.senderId, trackId: trackId || null });
      st.track = track || null;
      return PromiseCtor.resolve();
    } catch (error) {
      return PromiseCtor.reject(error);
    }
  });
  define(RTCRtpSender.prototype, "getParameters", function getParameters() {
    const st = priv.get(this);
    return {
      transactionId: String(st.transactionId || 0),
      encodings: [Object.assign({}, st.encoding)],
      codecs: [], headerExtensions: [], rtcp: { reducedSize: false },
    };
  });
  // maxBitrate, maxFramerate, scaleResolutionDownBy and active take effect on the next
  // frame; other fields (priority, networkPriority) are accepted and have no effect.
  define(RTCRtpSender.prototype, "setParameters", function setParameters(parameters) {
    const st = priv.get(this);
    try {
      if (!parameters || !Array.isArray(parameters.encodings)) {
        throw new TypeError("Failed to execute 'setParameters': encodings is required");
      }
      if (String(parameters.transactionId) !== String(st.transactionId || 0)) {
        throw new DOMExceptionCtor("The transaction id is stale", "InvalidModificationError");
      }
      if (parameters.encodings.length !== 1) {
        throw new DOMExceptionCtor("Only one encoding is supported", "InvalidModificationError");
      }
      const encoding = parameters.encodings[0] || {};
      if (encoding.scaleResolutionDownBy !== undefined && !(encoding.scaleResolutionDownBy >= 1)) {
        throw new RangeError("scaleResolutionDownBy must be at least 1");
      }
      const next = {};
      for (const key of ["active", "maxBitrate", "maxFramerate", "scaleResolutionDownBy", "priority", "networkPriority"]) {
        if (encoding[key] !== undefined) next[key] = encoding[key];
      }
      if (next.active === undefined) next.active = true;
      if (st.senderId !== null) {
        rt.call("pc.setSenderParameters", { id: st.pc.id, sender: st.senderId, encoding: next });
      }
      st.encoding = next;
      st.transactionId = (st.transactionId || 0) + 1;
      return PromiseCtor.resolve();
    } catch (error) {
      return PromiseCtor.reject(error);
    }
  });
  define(RTCRtpSender.prototype, "getStats", function getStats() {
    const st = priv.get(this);
    return st.pc.owner.getStats(st.track || undefined);
  });
  define(RTCRtpSender.prototype, "setStreams", function setStreams(...streams) {
    // The stream ids are announced in the next offer or answer.
    priv.get(this).streams = streams;
  });

  defineGetter(RTCRtpReceiver.prototype, "track", function () { return priv.get(this).track; });
  defineGetter(RTCRtpReceiver.prototype, "transport", function () { return pcTransports(priv.get(this).pc).dtls; });
  define(RTCRtpReceiver.prototype, "getParameters", function getParameters() {
    return { encodings: [], codecs: [], headerExtensions: [], rtcp: { reducedSize: false } };
  });
  define(RTCRtpReceiver.prototype, "getContributingSources", function getContributingSources() { return []; });
  define(RTCRtpReceiver.prototype, "getSynchronizationSources", function getSynchronizationSources() { return []; });
  define(RTCRtpReceiver.prototype, "getStats", function getStats() {
    const st = priv.get(this);
    return st.pc.owner.getStats(st.track || undefined);
  });

  // ------------------------------------------------------------ transceivers
  // `index` is the transceiver's position in the native list, which the native
  // operations use. mid and directions are read from the native transceiver.
  function makeTransceiver(pcState, kind, sender, receiver, direction, index) {
    const transceiver = Object.create(RTCRtpTransceiver.prototype);
    if (typeof bridge.brandNative === "function") bridge.brandNative(transceiver, "RTCRtpTransceiver");
    priv.set(transceiver, {
      pc: pcState, kind, sender, receiver, direction, index, stopped: false, sentBefore: !!priv.get(sender).track,
    });
    return transceiver;
  }
  function nativeTransceiver(transceiver) {
    const st = priv.get(transceiver);
    if (st.stopped || st.pc.closed) return null;
    try { return rt.call("pc.transceivers", { id: st.pc.id })[st.index] || null; } catch (e) { return null; }
  }
  defineGetter(RTCRtpTransceiver.prototype, "mid", function () {
    const native = nativeTransceiver(this);
    return native && native.mid ? native.mid : null;
  });
  defineGetter(RTCRtpTransceiver.prototype, "sender", function () { return priv.get(this).sender; });
  defineGetter(RTCRtpTransceiver.prototype, "receiver", function () { return priv.get(this).receiver; });
  defineGetter(RTCRtpTransceiver.prototype, "stopped", function () { return priv.get(this).stopped; });
  defineGetter(RTCRtpTransceiver.prototype, "currentDirection", function () {
    const native = nativeTransceiver(this);
    return native ? native.currentDirection : null;
  });
  Object.defineProperty(RTCRtpTransceiver.prototype, "direction", {
    configurable: true, enumerable: true,
    get() { return priv.get(this).direction; },
    set(value) {
      const st = priv.get(this);
      if (!["sendrecv", "sendonly", "recvonly", "inactive", "stopped"].includes(value)) {
        throw new TypeError("Invalid RTCRtpTransceiverDirection");
      }
      if (st.stopped) throw new DOMExceptionCtor("The transceiver is stopped", "InvalidStateError");
      if (value === "stopped") return;
      if (value !== st.direction) {
        st.direction = value;
        rt.call("pc.setDirection", { id: st.pc.id, index: st.index, direction: value });
      }
    },
  });
  define(RTCRtpTransceiver.prototype, "stop", function stop() {
    const st = priv.get(this);
    if (st.stopped) return;
    rt.call("pc.stopTransceiver", { id: st.pc.id, index: st.index });
    st.stopped = true;
    st.direction = "inactive";
  });
  define(RTCRtpTransceiver.prototype, "setCodecPreferences", function setCodecPreferences(codecs) {
    // Entries must be codecs Aries supports; the offer order follows the media
    // engine (H.264 first for video, Opus first for audio).
    const st = priv.get(this);
    const known = RECEIVE_CODECS[st.kind].map((c) => c.mimeType.toLowerCase());
    for (const codec of codecs || []) {
      if (!known.includes(String(codec.mimeType).toLowerCase())) {
        throw new DOMExceptionCtor("The codec is not supported", "InvalidModificationError");
      }
    }
  });

  // ------------------------------------------------------------ stats report
  // A read-only maplike (WebIDL): no Map in the prototype chain, entries kept privately.
  class RTCStatsReport {
    constructor() { throw new TypeError("Illegal constructor"); }
  }
  function makeStatsReport(entries) {
    const report = Object.create(RTCStatsReport.prototype);
    if (typeof bridge.brandNative === "function") bridge.brandNative(report, "RTCStatsReport");
    priv.set(report, new global.Map(entries));
    return report;
  }
  defineGetter(RTCStatsReport.prototype, "size", function () { return priv.get(this).size; });
  for (const name of ["get", "has", "keys", "values", "entries"]) {
    define(RTCStatsReport.prototype, name, function (...args) { return priv.get(this)[name](...args); });
  }
  define(RTCStatsReport.prototype, "forEach", function forEach(callback, thisArg) {
    priv.get(this).forEach((value, key) => callback.call(thisArg, value, key, this));
  });
  Object.defineProperty(RTCStatsReport.prototype, Symbol.iterator, {
    value: function () { return priv.get(this).entries(); }, writable: true, configurable: true,
  });
  Object.defineProperty(RTCStatsReport.prototype, Symbol.toStringTag, { value: "RTCStatsReport", configurable: true });

  // --------------------------------------------------------------- transports
  class RTCIceTransport extends EventTargetCtor {
    constructor() { super(); throw new TypeError("Illegal constructor"); }
  }
  class RTCDtlsTransport extends EventTargetCtor {
    constructor() { super(); throw new TypeError("Illegal constructor"); }
  }
  class RTCSctpTransport extends EventTargetCtor {
    constructor() { super(); throw new TypeError("Illegal constructor"); }
  }
  function makeTransport(Class, pcState, kind) {
    const object = Reflect.construct(EventTargetCtor, [], Class);
    if (typeof bridge.brandNative === "function") bridge.brandNative(object, Class.name);
    priv.set(object, { pc: pcState, kind });
    return object;
  }
  function transportInfo(pcState) {
    if (pcState.closed) {
      return { sctp: { state: "closed", maxMessageSize: 0 }, dtls: { state: "closed" }, ice: { state: "closed", gatheringState: "complete" } };
    }
    return rt.call("pc.transports", { id: pcState.id });
  }
  function pcTransports(pcState) {
    if (!pcState.transports) {
      const ice = makeTransport(RTCIceTransport, pcState, "ice");
      const dtls = makeTransport(RTCDtlsTransport, pcState, "dtls");
      priv.get(dtls).iceTransport = ice;
      const sctp = makeTransport(RTCSctpTransport, pcState, "sctp");
      priv.get(sctp).dtls = dtls;
      pcState.transports = { ice, dtls, sctp };
    }
    return pcState.transports;
  }
  defineGetter(RTCIceTransport.prototype, "state", function () { return transportInfo(priv.get(this).pc).ice.state; });
  defineGetter(RTCIceTransport.prototype, "gatheringState", function () { return transportInfo(priv.get(this).pc).ice.gatheringState; });
  defineGetter(RTCDtlsTransport.prototype, "state", function () { return transportInfo(priv.get(this).pc).dtls.state; });
  defineGetter(RTCDtlsTransport.prototype, "iceTransport", function () { return priv.get(this).iceTransport; });
  define(RTCDtlsTransport.prototype, "getRemoteCertificates", function getRemoteCertificates() {
    const encoded = transportInfo(priv.get(this).pc).dtls.remoteCertificate;
    return encoded ? [fromBase64(encoded).buffer] : [];
  });
  defineGetter(RTCSctpTransport.prototype, "transport", function () { return priv.get(this).dtls; });
  defineGetter(RTCSctpTransport.prototype, "state", function () { return transportInfo(priv.get(this).pc).sctp.state; });
  defineGetter(RTCSctpTransport.prototype, "maxMessageSize", function () { return transportInfo(priv.get(this).pc).sctp.maxMessageSize; });
  defineGetter(RTCSctpTransport.prototype, "maxChannels", function () {
    const info = transportInfo(priv.get(this).pc).sctp;
    return info.state === "connected" ? info.maxChannels : null;
  });

  // -------------------------------------------------------------- certificates
  class RTCCertificate {
    constructor() { throw new TypeError("Illegal constructor"); }
  }
  defineGetter(RTCCertificate.prototype, "expires", function () { return priv.get(this).expires; });
  define(RTCCertificate.prototype, "getFingerprints", function getFingerprints() {
    return priv.get(this).fingerprints.map((f) => Object.assign({}, f));
  });

  // ------------------------------------------------------------ RTCTrackEvent
  class RTCTrackEvent extends EventCtor {
    constructor(type, init) {
      super(type);
      const values = init || {};
      Object.defineProperty(this, "receiver", { value: values.receiver, enumerable: true });
      Object.defineProperty(this, "track", { value: values.track, enumerable: true });
      Object.defineProperty(this, "streams", { value: Object.freeze(values.streams || []), enumerable: true });
      Object.defineProperty(this, "transceiver", { value: values.transceiver, enumerable: true });
    }
  }

  // -------------------------------------------------------- RTCPeerConnection
  // The ICE agent does not report gathering failures, so `icecandidateerror`
  // is a valid handler name that never fires.
  const PC_EVENTS = [
    "icecandidate", "icecandidateerror", "track", "datachannel", "negotiationneeded",
    "signalingstatechange", "iceconnectionstatechange", "icegatheringstatechange",
    "connectionstatechange",
  ];

  function configurationFrom(init) {
    const config = {
      iceServers: [], iceTransportPolicy: "all", bundlePolicy: "balanced",
      rtcpMuxPolicy: "require", iceCandidatePoolSize: 0, certificates: [],
    };
    if (init === undefined || init === null) return config;
    if (typeof init !== "object") throw new TypeError("RTCConfiguration must be an object");
    if (init.iceServers !== undefined && init.iceServers !== null) {
      for (const server of Array.from(init.iceServers)) {
        if (server === null || typeof server !== "object" || server.urls === undefined) {
          throw new TypeError("Failed to construct 'RTCPeerConnection': 'urls' is required");
        }
        const urls = Array.isArray(server.urls) ? server.urls.map(String) : [String(server.urls)];
        for (const url of urls) {
          if (!/^(stun|stuns|turn|turns):/i.test(url)) {
            throw new DOMExceptionCtor("'" + url + "' is not a valid STUN/TURN URL", "SyntaxError");
          }
          if (/^turns?:/i.test(url) && (!server.username || !server.credential)) {
            throw new DOMExceptionCtor("Both username and credential are required for TURN", "InvalidAccessError");
          }
        }
        const entry = { urls };
        if (server.username !== undefined) entry.username = String(server.username);
        if (server.credential !== undefined) entry.credential = String(server.credential);
        config.iceServers.push(entry);
      }
    }
    if (init.iceTransportPolicy !== undefined) {
      if (init.iceTransportPolicy !== "all" && init.iceTransportPolicy !== "relay") {
        throw new TypeError("Invalid iceTransportPolicy");
      }
      config.iceTransportPolicy = init.iceTransportPolicy;
    }
    if (init.bundlePolicy !== undefined) config.bundlePolicy = String(init.bundlePolicy);
    if (init.rtcpMuxPolicy !== undefined) config.rtcpMuxPolicy = String(init.rtcpMuxPolicy);
    if (init.iceCandidatePoolSize !== undefined) config.iceCandidatePoolSize = Number(init.iceCandidatePoolSize) | 0;
    if (init.certificates !== undefined) {
      config.certificates = Array.from(init.certificates).map(function (certificate) {
        const state = certificate && priv.get(certificate);
        if (!state || state.certificateId === undefined) {
          throw new TypeError("Failed to construct 'RTCPeerConnection': invalid certificate");
        }
        return state.certificateId;
      });
    }
    return config;
  }

  function descriptionObject(raw) {
    if (!raw) return null;
    return new global.RTCSessionDescription({ type: raw.type, sdp: raw.sdp });
  }

  function requireOpen(st) {
    if (st.closed) throw new DOMExceptionCtor("RTCPeerConnection is closed", "InvalidStateError");
  }

  // The legacy callback form `method(args..., onSuccess, onFailure)` settles through the callbacks.
  function legacy(promise, success, failure) {
    if (typeof success !== "function") return promise;
    return promise.then(
      function (value) { success(value); },
      function (error) { if (typeof failure === "function") failure(error); else throw error; });
  }

  class RTCPeerConnection extends EventTargetCtor {
    constructor(configuration) {
      super();
      const config = configurationFrom(configuration);
      const created = rt.call("pc.create", { config });
      const st = {
        id: created.id, owner: this, config, closed: false, handlers: {},
        signaling: "stable", iceGathering: "new", iceConnection: "new", connection: "new",
        senders: [], transceivers: [], remoteStreams: new Map(), remoteTracks: [], transports: null,
        restartIce: false, remoteIsTrickle: null,
      };
      priv.set(this, st);
      wireHandlers(this, PC_EVENTS);
      rt.listen("pc:" + st.id, (event) => onPeerEvent(this, st, event));
    }

    static generateCertificate(algorithm) {
      try {
        if (algorithm !== undefined && algorithm !== null) {
          const name = typeof algorithm === "string" ? algorithm : algorithm.name;
          if (String(name).toUpperCase() !== "ECDSA") {
            throw new DOMExceptionCtor("Only ECDSA P-256 certificates are supported", "NotSupportedError");
          }
        }
        const made = rt.call("cert.generate", {});
        const certificate = Object.create(RTCCertificate.prototype);
        if (typeof bridge.brandNative === "function") bridge.brandNative(certificate, "RTCCertificate");
        priv.set(certificate, { certificateId: made.certificate, expires: made.expires, fingerprints: made.fingerprints });
        return PromiseCtor.resolve(certificate);
      } catch (error) {
        return PromiseCtor.reject(error);
      }
    }

    get signalingState() { return priv.get(this).signaling; }
    get iceGatheringState() { return priv.get(this).iceGathering; }
    get iceConnectionState() { return priv.get(this).iceConnection; }
    get connectionState() { return priv.get(this).connection; }
    // true when the remote end signalled trickle ICE, false when it did not, null before a remote description.
    get canTrickleIceCandidates() { return priv.get(this).remoteIsTrickle; }
    get sctp() {
      const st = priv.get(this);
      return st.closed ? null : pcTransports(st).sctp;
    }
    get idpErrorInfo() { return null; }
    get idpLoginUrl() { return null; }
    get peerIdentity() {
      return PromiseCtor.reject(new DOMExceptionCtor("Identity assertions are not supported", "NotSupportedError"));
    }

    get localDescription() { const d = descriptions(this); return d.pendingLocal || d.currentLocal; }
    get currentLocalDescription() { return descriptions(this).currentLocal; }
    get pendingLocalDescription() { return descriptions(this).pendingLocal; }
    get remoteDescription() { const d = descriptions(this); return d.pendingRemote || d.currentRemote; }
    get currentRemoteDescription() { return descriptions(this).currentRemote; }
    get pendingRemoteDescription() { return descriptions(this).pendingRemote; }

    getConfiguration() {
      const st = priv.get(this);
      return JSON.parse(JSON.stringify(st.config));
    }

    setConfiguration(configuration) {
      const st = priv.get(this);
      requireOpen(st);
      const config = configurationFrom(configuration);
      rt.call("pc.setConfiguration", { id: st.id, config });
      st.config = config;
    }

    // Marks the next offer as an ICE restart and asks for negotiation.
    restartIce() {
      const st = priv.get(this);
      requireOpen(st);
      st.restartIce = true;
      rt.call("pc.restartIce", { id: st.id });
    }

    createOffer(options, success, failure) {
      if (typeof options === "function") { failure = success; success = options; options = undefined; }
      const st = priv.get(this);
      let promise;
      try {
        requireOpen(st);
        const wanted = options || {};
        const restart = !!wanted.iceRestart || st.restartIce;
        // Legacy offerToReceive* adds a receive-only transceiver when none of that kind exists.
        for (const kind of ["audio", "video"]) {
          const flag = kind === "audio" ? wanted.offerToReceiveAudio : wanted.offerToReceiveVideo;
          if (flag && !st.transceivers.some((t) => priv.get(t).kind === kind && !priv.get(t).stopped)) {
            this.addTransceiver(kind, { direction: "recvonly" });
          }
        }
        promise = operation(this, "pc.createOffer", { iceRestart: restart }).then(function (offer) {
          if (restart) st.restartIce = false;
          return offer;
        });
      } catch (error) {
        promise = PromiseCtor.reject(error);
      }
      return legacy(promise, success, failure);
    }

    createAnswer(options, success, failure) {
      if (typeof options === "function") { failure = success; success = options; }
      return legacy(operation(this, "pc.createAnswer", {}), success, failure);
    }

    setLocalDescription(description, success, failure) {
      const body = description && typeof description === "object"
        ? { type: description.type, sdp: description.sdp } : {};
      return legacy(operation(this, "pc.setLocalDescription", body), success, failure);
    }

    setRemoteDescription(description, success, failure) {
      if (!description || typeof description !== "object") {
        return PromiseCtor.reject(new TypeError("Failed to execute 'setRemoteDescription': 1 argument required"));
      }
      const st = priv.get(this);
      const promise = operation(this, "pc.setRemoteDescription", { type: description.type, sdp: description.sdp })
        .then(function (value) {
          if (description.type !== "rollback") {
            st.remoteIsTrickle = /^a=ice-options:.*\btrickle\b/m.test(String(description.sdp || ""));
          }
          syncTransceivers(st);
          return value;
        });
      return legacy(promise, success, failure);
    }

    addIceCandidate(candidate, success, failure) {
      const init = candidate || {};
      return legacy(operation(this, "pc.addIceCandidate", {
        candidate: init.candidate || "", sdpMid: init.sdpMid ?? null,
        sdpMLineIndex: init.sdpMLineIndex ?? null, usernameFragment: init.usernameFragment ?? null,
      }), success, failure);
    }

    createDataChannel(label, options) {
      const st = priv.get(this);
      requireOpen(st);
      const init = options || {};
      label = String(label);
      if (label.length > 65535 || (init.protocol && String(init.protocol).length > 65535)) {
        throw new TypeError("Invalid RTCDataChannel options.");
      }
      if (init.maxPacketLifeTime !== undefined && init.maxRetransmits !== undefined) {
        throw new TypeError("Both maxPacketLifeTime and maxRetransmits cannot be set");
      }
      if (init.negotiated && (init.id === undefined || init.id === null)) {
        throw new TypeError("negotiated channels need an id");
      }
      if (init.id === 65535) throw new TypeError("Invalid RTCDataChannel id");
      const created = rt.call("pc.createDataChannel", {
        id: st.id, label,
        init: {
          ordered: init.ordered, maxPacketLifeTime: init.maxPacketLifeTime,
          maxRetransmits: init.maxRetransmits, protocol: init.protocol,
          negotiated: !!init.negotiated, id: init.id,
        },
      });
      return createChannel(created.dc, created.info);
    }

    addTrack(track, ...streams) {
      const st = priv.get(this);
      requireOpen(st);
      const trackId = bridge.trackId(track);
      if (!trackId) {
        throw new DOMExceptionCtor("This track has no capture source that can be sent", "InvalidAccessError");
      }
      for (const sender of st.senders) {
        if (priv.get(sender).track === track) {
          throw new DOMExceptionCtor("A sender already exists for the track", "InvalidAccessError");
        }
      }
      // Keep the JS list aligned with the native one (a remote offer adds transceivers).
      syncTransceivers(st);
      // A receive-only transceiver of this kind that never sent takes the track, as the
      // spec requires; the native peer is told which one so both sides stay in step.
      let transceiver = st.transceivers.find((t) => {
        const state = priv.get(t);
        return state.kind === track.kind && !state.stopped && !state.sentBefore &&
          !priv.get(state.sender).track && state.direction !== "inactive";
      });
      const result = rt.call("pc.addTrack", {
        id: st.id, trackId, streamId: streams.length ? streams[0].id : undefined,
        reuse: transceiver ? priv.get(transceiver).index : undefined,
      });
      let sender;
      if (transceiver) {
        const state = priv.get(transceiver);
        sender = state.sender;
        const senderState = priv.get(sender);
        senderState.senderId = result.sender;
        senderState.track = track;
        state.sentBefore = true;
        state.direction = state.direction === "recvonly" ? "sendrecv" : state.direction;
      } else {
        sender = makeSender(st, track.kind, result.sender, track);
        transceiver = makeTransceiver(st, track.kind, sender, makeReceiver(st, track.kind, null), "sendrecv", st.transceivers.length);
      }
      if (streams.length) priv.get(sender).streams = streams;
      st.senders.push(sender);
      if (!st.transceivers.includes(transceiver)) st.transceivers.push(transceiver);
      return sender;
    }

    removeTrack(sender) {
      const st = priv.get(this);
      requireOpen(st);
      const senderState = priv.get(sender);
      if (!senderState || senderState.pc !== st) {
        throw new DOMExceptionCtor("The sender does not belong to this connection", "InvalidAccessError");
      }
      if (senderState.senderId !== null) rt.call("pc.removeTrack", { id: st.id, sender: senderState.senderId });
      senderState.track = null;
      senderState.senderId = null;
      const index = st.senders.indexOf(sender);
      if (index >= 0) st.senders.splice(index, 1);
    }

    addTransceiver(trackOrKind, init) {
      const st = priv.get(this);
      requireOpen(st);
      const options = init || {};
      const direction = options.direction || "sendrecv";
      if (!["sendrecv", "sendonly", "recvonly", "inactive"].includes(direction)) {
        throw new TypeError("Invalid RTCRtpTransceiverDirection");
      }
      if (typeof trackOrKind === "string") {
        if (trackOrKind !== "audio" && trackOrKind !== "video") {
          throw new TypeError("The kind must be 'audio' or 'video'");
        }
        syncTransceivers(st);
        const index = st.transceivers.length;
        rt.call("pc.addTransceiver", { id: st.id, kind: trackOrKind, direction });
        const transceiver = makeTransceiver(
          st, trackOrKind, makeSender(st, trackOrKind, null, null), makeReceiver(st, trackOrKind, null), direction, index);
        st.transceivers.push(transceiver);
        return transceiver;
      }
      this.addTrack(trackOrKind, ...(options.streams || []));
      const transceiver = st.transceivers.find((t) => priv.get(priv.get(t).sender).track === trackOrKind);
      if (direction !== "sendrecv") transceiver.direction = direction;
      return transceiver;
    }

    getSenders() { return priv.get(this).senders.slice(); }
    getReceivers() { return priv.get(this).transceivers.map((t) => priv.get(t).receiver); }
    getTransceivers() { syncTransceivers(priv.get(this)); return priv.get(this).transceivers.slice(); }

    // `selector` (a track) limits RTP stats to that track's kind; transport and candidate stats always stay.
    getStats(selector) {
      const kind = selector && selector.kind;
      return operation(this, "pc.getStats", {}).then(function (stats) {
        const entries = [];
        const now = global.performance ? global.performance.now() : Date.now();
        for (const id of Object.keys(stats)) {
          const stat = stats[id] || {};
          const type = stat.type || "other";
          if (kind && /-rtp$/.test(type) && stat.kind !== undefined && stat.kind !== kind) continue;
          entries.push([id, Object.assign({ id, timestamp: now, type }, stat)]);
        }
        return makeStatsReport(entries);
      });
    }

    close() {
      const st = priv.get(this);
      if (st.closed) return;
      st.closed = true;
      st.signaling = "closed";
      st.iceConnection = "closed";
      st.connection = "closed";
      // Remote tracks end silently with the connection (stop() fires no event).
      for (const track of st.remoteTracks) track.stop();
      st.remoteTracks.length = 0;
      for (const transceiver of st.transceivers) priv.get(transceiver).stopped = true;
      try { rt.call("pc.close", { id: st.id }); } catch (e) { /* already gone */ }
      rt.unlisten("pc:" + st.id);
    }
  }

  // Adds JS transceivers for native ones created by a remote offer.
  function syncTransceivers(st) {
    if (st.closed) return;
    let native;
    try { native = rt.call("pc.transceivers", { id: st.id }); } catch (e) { return; }
    for (let index = st.transceivers.length; index < native.length; index++) {
      const entry = native[index];
      st.transceivers.push(makeTransceiver(
        st, entry.kind, makeSender(st, entry.kind, null, null), makeReceiver(st, entry.kind, null),
        entry.direction || "recvonly", index));
    }
  }

  function descriptions(pc) {
    const st = priv.get(pc);
    if (st.closed) return { currentLocal: null, pendingLocal: null, currentRemote: null, pendingRemote: null };
    const raw = rt.call("pc.descriptions", { id: st.id });
    return {
      currentLocal: descriptionObject(raw.currentLocal), pendingLocal: descriptionObject(raw.pendingLocal),
      currentRemote: descriptionObject(raw.currentRemote), pendingRemote: descriptionObject(raw.pendingRemote),
    };
  }

  function operation(pc, op, args) {
    try {
      const st = priv.get(pc);
      requireOpen(st);
      return rt.request(op, Object.assign({ id: st.id }, args)).then(function (value) {
        return value === null ? undefined : value;
      });
    } catch (error) {
      return PromiseCtor.reject(error);
    }
  }

  function onPeerEvent(pc, st, event) {
    if (st.closed) return;
    switch (event.type) {
      case "signaling": st.signaling = event.state; fire(pc, "signalingstatechange"); break;
      case "icegathering": st.iceGathering = event.state; fire(pc, "icegatheringstatechange"); break;
      case "iceconnection": st.iceConnection = event.state; fire(pc, "iceconnectionstatechange"); break;
      case "connection": st.connection = event.state; fire(pc, "connectionstatechange"); break;
      case "negotiationneeded": fire(pc, "negotiationneeded"); break;
      case "icecandidate": {
        let candidate = null;
        if (event.candidate) {
          candidate = new global.RTCIceCandidate({
            candidate: event.candidate, sdpMid: event.sdpMid ?? null,
            sdpMLineIndex: event.sdpMLineIndex ?? null, usernameFragment: event.usernameFragment ?? undefined,
          });
        }
        let iceEvent;
        try {
          iceEvent = new global.RTCPeerConnectionIceEvent("icecandidate", { candidate });
        } catch (e) {
          iceEvent = new EventCtor("icecandidate");
          Object.defineProperty(iceEvent, "candidate", { value: candidate, enumerable: true });
        }
        pc.dispatchEvent(iceEvent);
        break;
      }
      case "datachannel": {
        const channel = createChannel(event.dc, event.info);
        const channelEvent = new EventCtor("datachannel");
        Object.defineProperty(channelEvent, "channel", { value: channel, enumerable: true });
        pc.dispatchEvent(channelEvent);
        break;
      }
      case "track": {
        const track = rt.makeTrack(event.trackId, true);
        if (!track) break;
        st.remoteTracks.push(track);
        let stream = st.remoteStreams.get(event.streamId);
        if (stream) stream.addTrack(track);
        else {
          stream = bridge.makeStream([track]);
          st.remoteStreams.set(event.streamId, stream);
        }
        syncTransceivers(st);
        // Fill a transceiver without a receiving track for this kind, else add one.
        let transceiver = null;
        for (const candidate of st.transceivers) {
          const state = priv.get(candidate);
          if (state.kind === event.kind && !priv.get(state.receiver).track && !state.stopped) { transceiver = candidate; break; }
        }
        if (transceiver) priv.get(priv.get(transceiver).receiver).track = track;
        else {
          transceiver = makeTransceiver(
            st, event.kind, makeSender(st, event.kind, null, null), makeReceiver(st, event.kind, track),
            "recvonly", st.transceivers.length);
          st.transceivers.push(transceiver);
        }
        pc.dispatchEvent(new RTCTrackEvent("track", {
          receiver: priv.get(transceiver).receiver, track, streams: [stream], transceiver,
        }));
        break;
      }
    }
  }

  defineEventHandlers(RTCPeerConnection.prototype, PC_EVENTS);

  // Install over the signaling-only versions.
  function install(name, value) {
    Object.defineProperty(global, name, { value, writable: true, configurable: true, enumerable: false });
  }
  install("RTCPeerConnection", RTCPeerConnection);
  install("webkitRTCPeerConnection", RTCPeerConnection);
  install("RTCDataChannel", RTCDataChannel);
  install("RTCRtpSender", RTCRtpSender);
  install("RTCRtpReceiver", RTCRtpReceiver);
  install("RTCRtpTransceiver", RTCRtpTransceiver);
  install("RTCTrackEvent", RTCTrackEvent);
  install("RTCStatsReport", RTCStatsReport);
  install("RTCIceTransport", RTCIceTransport);
  install("RTCDtlsTransport", RTCDtlsTransport);
  install("RTCSctpTransport", RTCSctpTransport);
  install("RTCCertificate", RTCCertificate);
})
