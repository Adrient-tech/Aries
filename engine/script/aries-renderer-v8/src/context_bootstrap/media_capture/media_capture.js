// Aries: navigator.mediaDevices capture, MediaStreamTrack lifecycle for capture
// tracks, and HTMLMediaElement.srcObject. Evaluated once per window realm by
// media_capture/mod.rs with (bridge, global). It also creates `bridge.rt`, the
// shared runtime used by the WebRTC layer (webrtc/rtc.js).
(function (bridge, global) {
  "use strict";

  const JSONparse = global.JSON.parse;
  const JSONstringify = global.JSON.stringify;
  const MapCtor = global.Map;
  const WeakMapCtor = global.WeakMap;
  const PromiseCtor = global.Promise;
  const setTimeoutRef = global.setTimeout.bind(global);
  const DOMExceptionCtor = global.DOMException;
  const EventCtor = global.Event;

  // ---------------------------------------------------------------- runtime
  function makeError(error) {
    if (error.name === "TypeError") return new TypeError(error.message);
    const exception = new DOMExceptionCtor(error.message, error.name);
    if (error.name === "OverconstrainedError") {
      Object.defineProperty(exception, "constraint", { value: error.message, enumerable: true });
    }
    return exception;
  }

  function nativeCall(op, args) {
    const reply = JSONparse(bridge.call(op, JSONstringify(args === undefined ? {} : args)));
    if (reply.error) throw makeError(reply.error);
    return reply.ok;
  }

  const pending = new MapCtor(); // req -> {resolve, reject}
  const listeners = new MapCtor(); // "pc:<id>" | "dc:<id>" | "tr:<id>" -> handler(event)
  const watchers = new MapCtor(); // watch id -> fn() returning true when done
  let busyListeners = 0; // listeners other than per-track ones (those only need a slow poll)
  let nextReq = 1;
  let nextWatch = 1;
  let pumpScheduled = false;

  // Capture threads wake the page through its page waker, which runs `pump`
  // as a page task. The timer stays as a fallback: slow when woken, the old
  // 16/100 ms cadence when the page has no waker. Watchers (state checks
  // without an event) still need the fast timer.
  let woken = false;
  function schedulePump() {
    if (pumpScheduled) return;
    pumpScheduled = true;
    tryWakeHandler();
    const fast = pending.size > 0 || busyListeners > 0 || watchers.size > 0;
    const delay = woken ? (watchers.size > 0 ? 16 : 1000) : (fast ? 16 : 100);
    setTimeoutRef(pump, delay);
  }

  function pump() {
    pumpScheduled = false;
    runPump();
  }

  function runPump() {
    const events = JSONparse(bridge.poll(256));
    for (let i = 0; i < events.length; i++) dispatchEvent(events[i]);
    for (const [id, check] of Array.from(watchers)) {
      let done = false;
      try { done = check(); } catch (e) { done = true; }
      if (done) watchers.delete(id);
    }
    if (pending.size > 0 || listeners.size > 0 || watchers.size > 0) schedulePump();
  }

  // A wake from a capture thread drains at once; a pending timer stays.
  // The page's task route may not exist while the realm installs, so the
  // handler is tried again each time a pump is scheduled until it is set.
  function tryWakeHandler() {
    if (woken || typeof bridge.setWakeHandler !== "function") return;
    try { woken = !!bridge.setWakeHandler(runPump); } catch (e) { woken = false; }
  }
  tryWakeHandler();

  function dispatchEvent(event) {
    if (event.type === "done") {
      const entry = pending.get(event.req);
      if (!entry) return;
      pending.delete(event.req);
      if (event.ok) entry.resolve(event.value);
      else entry.reject(makeError(event.error));
      return;
    }
    let key;
    if (event.type === "trackended" || event.type === "trackunmute") key = "tr:" + event.trackId;
    else if (event.dc !== undefined && event.type.startsWith("dc-")) key = "dc:" + event.dc;
    else key = "pc:" + event.pc;
    const handler = listeners.get(key);
    if (handler) {
      try { handler(event); } catch (e) { /* a throwing handler must not stop the pump */ }
    }
  }

  // Runs `op` natively; resolves with the value delivered by its `done` event.
  function request(op, args) {
    const req = nextReq++;
    const body = Object.assign({}, args, { req });
    return new PromiseCtor(function (resolve, reject) {
      pending.set(req, { resolve, reject });
      try {
        nativeCall(op, body);
      } catch (error) {
        pending.delete(req);
        reject(error);
        return;
      }
      schedulePump();
    });
  }

  function listen(key, handler) {
    if (!listeners.has(key) && !key.startsWith("tr:")) busyListeners++;
    listeners.set(key, handler);
    schedulePump();
  }

  function unlisten(key) {
    if (listeners.delete(key) && !key.startsWith("tr:")) busyListeners--;
  }

  // ----------------------------------------------------------- track wrapping
  let nativeStopRef = null;

  // Wraps capture track `trackId` as a native MediaStreamTrack and follows its lifecycle.
  // Remote tracks start muted and unmute when media arrives.
  function wrapTrack(trackId, remote) {
    const track = bridge.makeTrack(trackId, !!remote);
    if (!track) return null;
    listen("tr:" + trackId, function (event) {
      if (event.type === "trackunmute") {
        bridge.setTrackMuted(track, false);
        track.dispatchEvent(new EventCtor("unmute"));
      } else if (event.type === "trackended") {
        if (nativeStopRef) nativeStopRef.call(track);
        unlisten("tr:" + trackId);
        track.dispatchEvent(new EventCtor("ended"));
      }
    });
    return track;
  }

  bridge.rt = {
    call: nativeCall,
    request,
    makeError,
    makeTrack: wrapTrack,
    listen,
    unlisten,
    watch(check) { watchers.set(nextWatch++, check); schedulePump(); },
    kick: schedulePump,
  };

  // ----------------------------------------------------------- constraints
  function constraintValue(value) {
    if (value === undefined || value === null) return undefined;
    if (typeof value === "number" || typeof value === "string") return value;
    if (Array.isArray(value)) return constraintValue(value[0]);
    if (typeof value === "object") {
      if (value.exact !== undefined) return constraintValue(value.exact);
      if (value.ideal !== undefined) return constraintValue(value.ideal);
      if (value.min !== undefined) return constraintValue(value.min);
      if (value.max !== undefined) return constraintValue(value.max);
    }
    return undefined;
  }

  function isExact(value) {
    return value !== null && typeof value === "object" && !Array.isArray(value) && value.exact !== undefined;
  }

  function normalizeConstraint(value, video) {
    if (value === undefined || value === null || value === false) return null;
    if (value === true) return {};
    if (typeof value !== "object") throw new TypeError("Invalid media constraints");
    const out = {};
    const deviceId = constraintValue(value.deviceId);
    if (typeof deviceId === "string") out.deviceId = deviceId;
    if (video) {
      const width = constraintValue(value.width);
      const height = constraintValue(value.height);
      const frameRate = constraintValue(value.frameRate);
      if (typeof width === "number") out.width = width;
      if (typeof height === "number") out.height = height;
      if (typeof frameRate === "number") out.frameRate = frameRate;
      // `exact` constraints fail with OverconstrainedError when the device cannot match.
      out.exact = {
        width: isExact(value.width), height: isExact(value.height), frameRate: isExact(value.frameRate),
      };
    }
    return out;
  }

  function currentOrigin() {
    try { return String(global.location.origin); } catch (e) { return ""; }
  }

  // Labels stay hidden until this realm has been granted capture once.
  let capturePermitted = false;

  // Constraints last applied to a track (`getConstraints()`).
  const appliedConstraints = new WeakMapCtor();

  function streamFromTracks(infos, constraints) {
    const tracks = [];
    for (let i = 0; i < infos.length; i++) {
      const track = wrapTrack(infos[i].trackId, false);
      if (!track) continue;
      const wanted = constraints && constraints[infos[i].kind];
      appliedConstraints.set(track, wanted && typeof wanted === "object" ? JSONparse(JSONstringify(wanted)) : {});
      tracks.push(track);
    }
    return bridge.makeStream(tracks);
  }

  // ------------------------------------------------------------- mediaDevices
  const MediaDevicesProto = global.MediaDevices && global.MediaDevices.prototype;

  function define(proto, name, fn, length) {
    Object.defineProperty(proto, name, {
      value: fn, writable: true, configurable: true, enumerable: true,
    });
    // Keep the function name and length that pages observe (WebIDL: the
    // number of required arguments).
    Object.defineProperty(fn, "name", { value: name, configurable: true });
    if (length !== undefined) Object.defineProperty(fn, "length", { value: length, configurable: true });
  }

  if (MediaDevicesProto) {
    // The native operations stay the receiver check: they reject a receiver
    // that is not a real MediaDevices with a TypeError, and keep a promise
    // pending for one whose document was discarded.
    const nativeEnumerate = MediaDevicesProto.enumerateDevices;
    const handlerDescriptor = Object.getOwnPropertyDescriptor(MediaDevicesProto, "ondevicechange");
    const brandCheck = handlerDescriptor && handlerDescriptor.get;
    const checkReceiver = function (receiver) {
      if (typeof brandCheck === "function") brandCheck.call(receiver);
    };

    define(MediaDevicesProto, "getUserMedia", function getUserMedia(constraints) {
      try {
        checkReceiver(this);
        if (!global.isSecureContext) {
          throw new DOMExceptionCtor("getUserMedia requires a secure context", "SecurityError");
        }
        const audio = normalizeConstraint(constraints && constraints.audio, false);
        const video = normalizeConstraint(constraints && constraints.video, true);
        if (!audio && !video) {
          throw new TypeError("Failed to execute 'getUserMedia' on 'MediaDevices': At least one of audio and video must be requested");
        }
        return request("capture.getUserMedia", { origin: currentOrigin(), audio, video }).then(function (value) {
          capturePermitted = true;
          return streamFromTracks(value.tracks, constraints);
        });
      } catch (error) {
        return PromiseCtor.reject(error);
      }
    }, 0);

    define(MediaDevicesProto, "getDisplayMedia", function getDisplayMedia(constraints) {
      try {
        checkReceiver(this);
        if (!global.isSecureContext) {
          throw new DOMExceptionCtor("getDisplayMedia requires a secure context", "SecurityError");
        }
        const wantsAudio = !!(constraints && constraints.audio);
        const wantsVideo = !constraints || constraints.video === undefined || !!constraints.video;
        if (!wantsVideo) throw new TypeError("Failed to execute 'getDisplayMedia' on 'MediaDevices': video must be requested");
        return request("capture.getDisplayMedia", {
          origin: currentOrigin(), video: true, audio: wantsAudio,
        }).then(function (value) { return streamFromTracks(value.tracks, constraints); });
      } catch (error) {
        return PromiseCtor.reject(error);
      }
    }, 0);

    const listDevices = function () {
        const list = nativeCall("capture.enumerateDevices", { withLabels: capturePermitted });
        const infoProto = global.MediaDeviceInfo && global.MediaDeviceInfo.prototype;
        const inputProto = (global.InputDeviceInfo && global.InputDeviceInfo.prototype) || infoProto;
        const devices = list.map(function (entry) {
          const proto = entry.kind === "audiooutput" ? infoProto : inputProto;
          const device = Object.create(proto || Object.prototype);
          for (const key of ["deviceId", "kind", "label", "groupId"]) {
            Object.defineProperty(device, key, { value: entry[key], enumerable: true, configurable: true });
          }
          Object.defineProperty(device, "toJSON", {
            value() { return { deviceId: entry.deviceId, kind: entry.kind, label: entry.label, groupId: entry.groupId }; },
            configurable: true,
          });
          return device;
        });
        return devices;
    };

    define(MediaDevicesProto, "enumerateDevices", function enumerateDevices() {
      let gate;
      try {
        gate = typeof nativeEnumerate === "function" ? nativeEnumerate.call(this) : PromiseCtor.resolve();
      } catch (error) {
        return PromiseCtor.reject(error);
      }
      return PromiseCtor.resolve(gate).then(function () { return listDevices(); });
    }, 0);
  }

  // ------------------------------------------------------- track lifecycle
  const TrackProto = global.MediaStreamTrack && global.MediaStreamTrack.prototype;
  if (TrackProto) {
    const nativeStop = TrackProto.stop;
    const nativeClone = TrackProto.clone;
    const nativeSettings = TrackProto.getSettings;
    nativeStopRef = nativeStop;

    define(TrackProto, "stop", function stop() {
      nativeStop.call(this);
      const id = bridge.trackId(this);
      if (id) {
        nativeCall("track.stop", { trackId: id });
        unlisten("tr:" + id);
      }
    });

    define(TrackProto, "clone", function clone() {
      const copy = nativeClone.call(this);
      const id = bridge.trackId(this);
      if (id && copy) {
        const cloneId = nativeCall("track.clone", { trackId: id }).trackId;
        bridge.adoptTrack(copy, cloneId);
        const constraints = appliedConstraints.get(this);
        if (constraints) appliedConstraints.set(copy, constraints);
        // The clone follows the same lifecycle events as the original.
        listen("tr:" + cloneId, function (event) {
          if (event.type === "trackended") {
            nativeStop.call(copy);
            unlisten("tr:" + cloneId);
            copy.dispatchEvent(new EventCtor("ended"));
          } else if (event.type === "trackunmute") {
            bridge.setTrackMuted(copy, false);
            copy.dispatchEvent(new EventCtor("unmute"));
          }
        });
      }
      return copy;
    });

    // `enabled = false` makes encoders send black frames or silence and paints black.
    const enabledDescriptor = Object.getOwnPropertyDescriptor(TrackProto, "enabled");
    if (enabledDescriptor && enabledDescriptor.set) {
      Object.defineProperty(TrackProto, "enabled", {
        configurable: true,
        enumerable: true,
        get: enabledDescriptor.get,
        set(value) {
          enabledDescriptor.set.call(this, value);
          const id = bridge.trackId(this);
          if (id) nativeCall("track.setEnabled", { trackId: id, enabled: !!value });
        },
      });
    }

    define(TrackProto, "getSettings", function getSettings() {
      const id = bridge.trackId(this);
      if (!id) return nativeSettings.call(this);
      const info = nativeCall("track.info", { trackId: id });
      const settings = { deviceId: info.deviceId };
      if (info.kind === "video") {
        if (info.width) { settings.width = info.width; settings.height = info.height; }
        if (info.frameRate) settings.frameRate = info.frameRate;
      }
      return settings;
    });

    define(TrackProto, "getCapabilities", function getCapabilities() {
      const id = bridge.trackId(this);
      const info = id ? nativeCall("track.info", { trackId: id }) : null;
      return info && info.kind === "video" ? { deviceId: info.deviceId } : {};
    });

    define(TrackProto, "getConstraints", function getConstraints() {
      const applied = appliedConstraints.get(this);
      return applied ? JSONparse(JSONstringify(applied)) : {};
    });

    // Video constraints re-open the camera with the new size and frame rate;
    // a failing request leaves the running camera untouched.
    define(TrackProto, "applyConstraints", function applyConstraints(constraints) {
      try {
        const wanted = constraints === undefined || constraints === null ? {} : constraints;
        const id = bridge.trackId(this);
        const remember = () => { appliedConstraints.set(this, JSONparse(JSONstringify(wanted))); };
        if (!id || this.kind !== "video") {
          remember();
          return PromiseCtor.resolve();
        }
        const video = normalizeConstraint(wanted, true) || { exact: {} };
        return request("capture.applyConstraints", { trackId: id, video }).then(remember);
      } catch (error) {
        return PromiseCtor.reject(error);
      }
    });
  }

  // -------------------------------------------------------------- srcObject
  const MediaElementProto = global.HTMLMediaElement && global.HTMLMediaElement.prototype;
  const streams = new WeakMapCtor();
  const playbacks = new WeakMapCtor(); // element -> {id, sync}
  const ticking = new WeakMapCtor(); // element -> true while a repaint watcher runs

  function firstTrackId(stream, kind) {
    const tracks = stream.getTracks();
    for (let i = 0; i < tracks.length; i++) {
      if (tracks[i].kind === kind && tracks[i].readyState === "live") {
        const id = bridge.trackId(tracks[i]);
        if (id) return id;
      }
    }
    return 0;
  }

  function fire(element, type) {
    try { element.dispatchEvent(new EventCtor(type)); } catch (e) { /* element detached */ }
  }

  function stopPlayback(element) {
    const playback = playbacks.get(element);
    if (!playback) return;
    playbacks.delete(element);
    element.removeEventListener("volumechange", playback.sync);
    element.removeEventListener("pause", playback.pause);
    element.removeEventListener("play", playback.resume);
    element.removeEventListener("playing", playback.resume);
    try { nativeCall("capture.stopPlayback", { playback: playback.id }); } catch (e) { /* already stopped */ }
  }

  // Plays the stream's audio on the default output device. Volume and mute follow the element.
  function startPlayback(element, audioTrackId) {
    let started;
    try {
      started = nativeCall("capture.playAudio", { trackId: audioTrackId });
    } catch (e) {
      return; // no output device: the element stays silent
    }
    const playback = { id: started.playback, paused: false };
    const apply = function () {
      try {
        nativeCall("capture.setPlayback", {
          playback: playback.id, gain: element.muted ? 0 : element.volume, paused: playback.paused,
        });
      } catch (e) { /* playback ended */ }
    };
    playback.sync = apply;
    playback.pause = function () { playback.paused = true; apply(); };
    playback.resume = function () { playback.paused = false; apply(); };
    playbacks.set(element, playback);
    element.addEventListener("volumechange", playback.sync);
    element.addEventListener("pause", playback.pause);
    element.addEventListener("play", playback.resume);
    element.addEventListener("playing", playback.resume);
    apply();
  }

  if (MediaElementProto && !("srcObject" in MediaElementProto)) {
    Object.defineProperty(MediaElementProto, "srcObject", {
      configurable: true,
      enumerable: true,
      get() { return streams.has(this) ? streams.get(this) : null; },
      set(stream) {
        if (stream !== null && stream !== undefined &&
            !(global.MediaStream && stream instanceof global.MediaStream)) {
          throw new TypeError("Failed to set the 'srcObject' property on 'HTMLMediaElement': The provided value is not of type 'MediaProvider'.");
        }
        const element = this;
        stopPlayback(element);
        if (!stream) {
          streams.delete(element);
          bridge.setElementTrack(element, 0);
          return;
        }
        streams.set(element, stream);
        // The paint path draws the video track; audio goes to the speakers.
        const videoId = firstTrackId(stream, "video");
        const audioId = firstTrackId(stream, "audio");
        bridge.setElementTrack(element, videoId || audioId);
        if (audioId) startPlayback(element, audioId);
        // Repaint when the stream has a new frame; the watcher ends when srcObject is cleared.
        if (videoId && !ticking.has(element)) {
          ticking.set(element, true);
          bridge.rt.watch(function () {
            if (bridge.tickElement(element)) return false;
            ticking.delete(element);
            return true;
          });
        }
        // Report media readiness when the first frame exists (the source has a size).
        const ready = function () {
          if (streams.get(element) !== stream) return true;
          if (videoId) {
            const info = nativeCall("track.info", { trackId: videoId });
            if (!info.width) return false;
          }
          fire(element, "loadedmetadata");
          fire(element, "loadeddata");
          fire(element, "canplay");
          if (element.autoplay) fire(element, "playing");
          return true;
        };
        if (!ready()) bridge.rt.watch(ready);
      },
    });
  }
})
