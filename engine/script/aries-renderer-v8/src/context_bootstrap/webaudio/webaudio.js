// Web Audio for Aries (Window realm). Evaluated once per window as a
// function (bridge, global). The audio engine is native (aries-webaudio);
// this file is the script-facing API: AudioContext, OfflineAudioContext,
// AudioBuffer, every node, AudioParam, PeriodicWave, AudioWorklet and
// AudioWorkletNode. `bridge.call(op, json, bytes)` runs a native operation.
(function (bridge, global) {
  "use strict";

  const call = bridge.call;
  const JSONstringify = global.JSON.stringify;
  const JSONparse = global.JSON.parse;
  const PromiseCtor = global.Promise;
  const MapCtor = global.Map;
  const WeakMapCtor = global.WeakMap;
  const WeakRefCtor = global.WeakRef;
  const Float32ArrayCtor = global.Float32Array;
  const Uint8ArrayCtor = global.Uint8Array;
  const ArrayBufferCtor = global.ArrayBuffer;
  const setTimeoutRef = global.setTimeout.bind(global);
  const DOMExceptionCtor = global.DOMException;
  const TOKEN = { illegal: true };
  const P = new WeakMapCtor(); // object -> internal state

  // ---- native helpers ----------------------------------------------------
  function native(op, args, bytes) {
    return call(op, JSONstringify(args === undefined ? {} : args), bytes);
  }
  function nativeJson(op, args, bytes) {
    const reply = native(op, args, bytes);
    return reply === undefined ? null : JSONparse(reply);
  }
  function floatsOf(bytes) {
    return new Float32ArrayCtor(bytes.buffer, bytes.byteOffset, bytes.byteLength >> 2);
  }
  function domError(name, message) { return new DOMExceptionCtor(message, name); }
  function isFiniteNumber(v) { return typeof v === "number" && v === v && v !== Infinity && v !== -Infinity; }
  function toNumber(v, what) {
    const n = +v;
    if (!isFiniteNumber(n)) throw new TypeError("The provided " + what + " is not a finite number.");
    return n;
  }
  function checkTime(v, what) {
    const n = toNumber(v, what);
    if (n < 0) throw new RangeError("The " + what + " cannot be negative.");
    return n;
  }
  function isContext(v) { return v !== null && typeof v === "object" && P.has(v) && P.get(v).isContext === true; }
  function define(name, ctor) {
    Object.defineProperty(global, name, { value: ctor, writable: true, configurable: true, enumerable: false });
  }
  function tag(ctor, name) {
    Object.defineProperty(ctor.prototype, global.Symbol.toStringTag, { value: name, configurable: true });
  }
  function defineHandler(proto, type) {
    const key = "on" + type;
    Object.defineProperty(proto, key, {
      enumerable: true, configurable: true,
      get() { const st = P.get(this); return (st && st.handlers && st.handlers[type]) || null; },
      set(fn) {
        const st = P.get(this);
        if (!st.handlers) st.handlers = {};
        if (!st.bridged) st.bridged = {};
        if (!st.bridged[type]) {
          st.bridged[type] = true;
          const self = this;
          this.addEventListener(type, function (event) {
            const h = P.get(self).handlers[type];
            if (typeof h === "function") h.call(self, event);
          });
        }
        st.handlers[type] = typeof fn === "function" ? fn : null;
      },
    });
  }
  function fire(target, type, init) {
    const event = new global.Event(type, init);
    if (init) for (const k of Object.keys(init)) { try { Object.defineProperty(event, k, { value: init[k] }); } catch (e) { /* read-only */ } }
    target.dispatchEvent(event);
  }

  // ---- event pump ---------------------------------------------------------
  const contexts = new MapCtor(); // id -> context
  const decodes = new MapCtor(); // request id -> { resolve, reject, success, error, ctx }
  const moduleLoads = new MapCtor();
  let nextRequest = 1;
  let pumpTimer = 0;
  let busy = 0;

  function anyRunning() {
    for (const ctx of contexts.values()) {
      const st = P.get(ctx);
      if (st.lastState === "running" || st.offlineRendering || st.scriptProcessors > 0) return true;
    }
    return false;
  }
  function schedulePump() {
    if (pumpTimer || contexts.size === 0) return;
    const fast = busy > 0 || anyRunning();
    pumpTimer = setTimeoutRef(pump, fast ? 8 : 100);
  }
  function pump() {
    pumpTimer = 0;
    let events = [];
    try { events = nativeJson("poll") || []; } catch (e) { events = []; }
    for (const event of events) {
      try { handleEvent(event); } catch (e) { /* a listener threw; keep pumping */ }
    }
    schedulePump();
  }
  function nodeOf(ctx, id) {
    const ref = P.get(ctx).nodes.get(id);
    return ref ? ref.deref() : undefined;
  }
  function handleEvent(e) {
    const ctx = contexts.get(e.ctx);
    if (!ctx) return;
    const st = P.get(ctx);
    switch (e.type) {
      case "statechange": {
        const info = nativeJson("ctx.info", { ctx: st.id });
        if (info.state !== st.lastState) {
          st.lastState = info.state;
          fire(ctx, "statechange");
          if (info.state === "closed") {
            contexts.delete(st.id);
            stopWorklet(st);
            try { native("ctx.release", { ctx: st.id }); } catch (x) { /* gone */ }
          }
        }
        break;
      }
      case "ended": { const n = nodeOf(ctx, e.node); if (n) fire(n, "ended"); break; }
      case "complete": {
        const bytes = native("result.take", { ctx: st.id, result: e.result });
        const buffer = bufferFromBytes(e.numberOfChannels, e.length, e.sampleRate, floatsOf(bytes));
        st.offlineRendering = false;
        busy--;
        st.lastState = "closed";
        st.endTime = st.length / st.sampleRate;
        if (st.renderResolve) st.renderResolve(buffer);
        fire(ctx, "statechange");
        ctx.dispatchEvent(new OfflineAudioCompletionEvent("complete", { renderedBuffer: buffer }));
        contexts.delete(st.id);
        try { native("ctx.release", { ctx: st.id }); } catch (x) { /* gone */ }
        break;
      }
      case "decoded": {
        const request = decodes.get(e.req);
        if (!request) break;
        decodes.delete(e.req);
        busy--;
        if (e.ok) {
          const bytes = native("result.take", { ctx: st.id, result: e.result });
          const buffer = bufferFromBytes(e.numberOfChannels, e.length, e.sampleRate, floatsOf(bytes));
          request.resolve(buffer);
          if (typeof request.success === "function") try { request.success(buffer); } catch (x) { /* callback threw */ }
        } else {
          const error = domError("EncodingError", "Unable to decode audio data");
          request.reject(error);
          if (typeof request.error === "function") try { request.error(error); } catch (x) { /* callback threw */ }
        }
        break;
      }
      case "audioprocess": runScriptProcess(ctx, e); break;
      case "registered": st.registered.add(e.name); break;
      case "moduleloaded": {
        const load = moduleLoads.get(e.req);
        if (!load) break;
        moduleLoads.delete(e.req);
        busy--;
        if (e.ok) load.resolve(undefined);
        else load.reject(domError("AbortError", "Unable to load the audio worklet module: " + e.error));
        break;
      }
      case "workletmessage": {
        const n = nodeOf(ctx, e.node);
        if (n) P.get(n).port._deliver(JSONparse(e.message));
        break;
      }
      case "processorerror": {
        const n = nodeOf(ctx, e.node);
        if (n) fire(n, "processorerror");
        break;
      }
      default: break;
    }
  }

  // ---- AudioBuffer ------------------------------------------------------------
  function bufferFromBytes(channels, length, rate, floats) {
    const buffer = new AudioBuffer({ numberOfChannels: channels, length, sampleRate: rate });
    const data = P.get(buffer).data;
    for (let c = 0; c < channels; c++) data[c].set(floats.subarray(c * length, (c + 1) * length));
    return buffer;
  }
  function bufferDescription(buffer) {
    const st = P.get(buffer);
    const total = st.length * st.channels;
    const all = new Float32ArrayCtor(total);
    for (let c = 0; c < st.channels; c++) all.set(st.data[c], c * st.length);
    return { description: { sampleRate: st.rate, numberOfChannels: st.channels, length: st.length }, bytes: all };
  }

  class AudioBuffer {
    constructor(options) {
      if (options === undefined || options === null || typeof options !== "object") {
        throw new TypeError("Failed to construct 'AudioBuffer': 1 argument required, but only 0 present.");
      }
      const channels = options.numberOfChannels === undefined ? 1 : options.numberOfChannels >>> 0;
      const length = options.length >>> 0;
      const rate = +options.sampleRate;
      if (channels < 1 || channels > 32) throw domError("NotSupportedError", "The number of channels provided (" + channels + ") is outside the range [1, 32].");
      if (length < 1) throw domError("NotSupportedError", "The number of frames provided (" + length + ") is less than or equal to the minimum bound (0).");
      if (!(rate >= 3000 && rate <= 768000)) throw domError("NotSupportedError", "The sample rate provided (" + rate + ") is outside the range [3000, 768000].");
      const data = [];
      for (let c = 0; c < channels; c++) data.push(new Float32ArrayCtor(length));
      P.set(this, { channels, length, rate, data });
    }
    get length() { return P.get(this).length; }
    get numberOfChannels() { return P.get(this).channels; }
    get sampleRate() { return P.get(this).rate; }
    get duration() { const st = P.get(this); return st.length / st.rate; }
    getChannelData(channel) {
      const st = P.get(this);
      channel = channel >>> 0;
      if (channel >= st.channels) throw domError("IndexSizeError", "channel index (" + channel + ") exceeds number of channels (" + st.channels + ")");
      return st.data[channel];
    }
    copyFromChannel(destination, channelNumber, bufferOffset) {
      const st = P.get(this);
      channelNumber >>>= 0; bufferOffset = bufferOffset === undefined ? 0 : bufferOffset >>> 0;
      if (channelNumber >= st.channels) throw domError("IndexSizeError", "channelNumber exceeds the number of channels");
      if (bufferOffset >= st.length) return;
      const count = Math.min(destination.length, st.length - bufferOffset);
      destination.set(st.data[channelNumber].subarray(bufferOffset, bufferOffset + count));
    }
    copyToChannel(source, channelNumber, bufferOffset) {
      const st = P.get(this);
      channelNumber >>>= 0; bufferOffset = bufferOffset === undefined ? 0 : bufferOffset >>> 0;
      if (channelNumber >= st.channels) throw domError("IndexSizeError", "channelNumber exceeds the number of channels");
      if (bufferOffset >= st.length) return;
      const count = Math.min(source.length, st.length - bufferOffset);
      st.data[channelNumber].set(source.subarray(0, count), bufferOffset);
    }
  }
  tag(AudioBuffer, "AudioBuffer");

  // ---- AudioParam --------------------------------------------------------------
  class AudioParam {
    constructor(token, node, name, info) {
      if (token !== TOKEN) throw new TypeError("Illegal constructor");
      P.set(this, { node, name, info });
    }
    _op(action, extra) {
      const st = P.get(this);
      const nst = P.get(st.node);
      return nativeJson("param", Object.assign({ ctx: P.get(nst.ctx).id, node: nst.id, param: st.name, action }, extra));
    }
    get value() { return this._op("get"); }
    set value(v) { this._op("set", { value: toNumber(v, "value") }); }
    get defaultValue() { return P.get(this).info.default; }
    get minValue() { return P.get(this).info.min; }
    get maxValue() { return P.get(this).info.max; }
    get automationRate() { return P.get(this).rate || P.get(this).info.rate; }
    set automationRate(v) {
      if (v !== "a-rate" && v !== "k-rate") return;
      this._op("rate", { rate: v });
      P.get(this).rate = v;
    }
    setValueAtTime(value, startTime) { this._op("setValueAtTime", { value: toNumber(value, "value"), time: checkTime(startTime, "startTime") }); return this; }
    linearRampToValueAtTime(value, endTime) { this._op("linearRamp", { value: toNumber(value, "value"), time: checkTime(endTime, "endTime") }); return this; }
    exponentialRampToValueAtTime(value, endTime) {
      value = toNumber(value, "value");
      if (value === 0) throw new RangeError("The float target value provided (0) should not be in the range (-1.40130e-45, 1.40130e-45).");
      this._op("exponentialRamp", { value, time: checkTime(endTime, "endTime") }); return this;
    }
    setTargetAtTime(target, startTime, timeConstant) {
      this._op("setTarget", { value: toNumber(target, "target"), time: checkTime(startTime, "startTime"), timeConstant: toNumber(timeConstant, "timeConstant") }); return this;
    }
    setValueCurveAtTime(values, startTime, duration) {
      const curve = Float32ArrayCtor.from(values);
      if (curve.length < 2) throw domError("InvalidStateError", "The curve must have at least two values.");
      duration = toNumber(duration, "duration");
      if (duration <= 0) throw new RangeError("The duration provided must be strictly positive.");
      const st = P.get(this);
      const nst = P.get(st.node);
      nativeJson("param", { ctx: P.get(nst.ctx).id, node: nst.id, param: st.name, action: "curve", time: checkTime(startTime, "startTime"), duration }, curve);
      return this;
    }
    cancelScheduledValues(cancelTime) { this._op("cancel", { time: checkTime(cancelTime, "cancelTime") }); return this; }
    cancelAndHoldAtTime(cancelTime) { this._op("cancelAndHold", { time: checkTime(cancelTime, "cancelTime") }); return this; }
  }
  tag(AudioParam, "AudioParam");

  class AudioParamMap {
    constructor(token, entries) {
      if (token !== TOKEN) throw new TypeError("Illegal constructor");
      P.set(this, { map: new MapCtor(entries) });
    }
    get size() { return P.get(this).map.size; }
    get(k) { return P.get(this).map.get(k); }
    has(k) { return P.get(this).map.has(k); }
    forEach(fn, thisArg) { P.get(this).map.forEach((v, k) => fn.call(thisArg, v, k, this)); }
    entries() { return P.get(this).map.entries(); }
    keys() { return P.get(this).map.keys(); }
    values() { return P.get(this).map.values(); }
    [global.Symbol.iterator]() { return P.get(this).map.entries(); }
  }
  tag(AudioParamMap, "AudioParamMap");

  // ---- AudioNode ------------------------------------------------------------------
  const releaser = new global.FinalizationRegistry(function (held) {
    try { native("node.release", { ctx: held.ctx, node: held.node }); } catch (e) { /* context is gone */ }
  });

  function checkContext(context, who) {
    if (!isContext(context)) throw new TypeError("Failed to construct '" + who + "': parameter 1 is not of type 'BaseAudioContext'.");
    if (P.get(context).closed) throw domError("InvalidStateError", "Failed to construct '" + who + "': The audio context has been closed.");
  }

  // Creates the native node and wires the script object to it.
  function initNode(node, context, kind, options, bytes) {
    const cst = P.get(context);
    const info = nativeJson("node.create", { ctx: cst.id, kind, options: options || {} }, bytes);
    const params = {};
    for (const name of Object.keys(info.params || {})) params[name] = new AudioParam(TOKEN, node, name, info.params[name]);
    P.set(node, Object.assign(P.get(node) || {}, { ctx: context, id: info.id, info, params, connections: 0 }));
    cst.nodes.set(info.id, new WeakRefCtor(node));
    releaser.register(node, { ctx: cst.id, node: info.id });
    return info;
  }

  class AudioNode extends global.EventTarget {
    constructor(token) {
      if (token !== TOKEN) throw new TypeError("Illegal constructor");
      super();
      P.set(this, {});
    }
    get context() { return P.get(this).ctx; }
    get numberOfInputs() { return P.get(this).info.numberOfInputs; }
    get numberOfOutputs() { return P.get(this).info.numberOfOutputs; }
    get channelCount() { return P.get(this).info.channelCount; }
    set channelCount(v) {
      const st = P.get(this);
      v = v >>> 0;
      nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "channelCount", value: v });
      st.info.channelCount = v;
    }
    get channelCountMode() { return P.get(this).info.channelCountMode; }
    set channelCountMode(v) {
      const st = P.get(this);
      nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "channelCountMode", value: String(v) });
      st.info.channelCountMode = String(v);
    }
    get channelInterpretation() { return P.get(this).info.channelInterpretation; }
    set channelInterpretation(v) {
      const st = P.get(this);
      nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "channelInterpretation", value: String(v) });
      st.info.channelInterpretation = String(v);
    }
    connect(destination, output, input) {
      const st = P.get(this);
      output = output === undefined ? 0 : output >>> 0;
      input = input === undefined ? 0 : input >>> 0;
      const args = { ctx: P.get(st.ctx).id, from: st.id, output, input };
      if (destination instanceof AudioNode) {
        const dst = P.get(destination);
        if (dst.ctx !== st.ctx) throw domError("InvalidAccessError", "Cannot connect to a node of a different context.");
        args.to = dst.id;
        nativeJson("node.connect", args);
        return destination;
      }
      if (destination instanceof AudioParam) {
        const pst = P.get(destination);
        const owner = P.get(pst.node);
        if (owner.ctx !== st.ctx) throw domError("InvalidAccessError", "Cannot connect to a param of a different context.");
        args.to = owner.id;
        args.toParam = pst.name;
        nativeJson("node.connect", args);
        return undefined;
      }
      throw new TypeError("Failed to execute 'connect' on 'AudioNode': parameter 1 is not of type 'AudioNode'.");
    }
    disconnect(destination, output, input) {
      const st = P.get(this);
      const args = { ctx: P.get(st.ctx).id, from: st.id };
      if (destination === undefined) {
        nativeJson("node.disconnect", args);
        return;
      }
      if (typeof destination === "number") {
        args.output = destination >>> 0;
        nativeJson("node.disconnect", args);
        return;
      }
      if (output !== undefined) args.output = output >>> 0;
      if (input !== undefined) args.input = input >>> 0;
      if (destination instanceof AudioNode) args.to = P.get(destination).id;
      else if (destination instanceof AudioParam) {
        const pst = P.get(destination);
        args.to = P.get(pst.node).id;
        args.toParam = pst.name;
      } else throw new TypeError("Failed to execute 'disconnect' on 'AudioNode': parameter 1 is not of type 'AudioNode'.");
      nativeJson("node.disconnect", args);
    }
  }
  tag(AudioNode, "AudioNode");

  function defineParams(ctor, names) {
    for (const name of names) {
      Object.defineProperty(ctor.prototype, name, { enumerable: true, configurable: true, get() { return P.get(this).params[name]; } });
    }
  }
  function defineProp(ctor, name, native_name, convert, cacheKey) {
    Object.defineProperty(ctor.prototype, name, {
      enumerable: true, configurable: true,
      get() { return P.get(this)[cacheKey || name]; },
      set(v) {
        const st = P.get(this);
        v = convert ? convert(v) : v;
        nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: native_name || name, value: v });
        st[cacheKey || name] = v;
      },
    });
  }
  function nodeOptions(options) {
    const out = {};
    if (options && typeof options === "object") for (const k of Object.keys(options)) out[k] = options[k];
    return out;
  }
  function createNodeClass(name, kind, params, init) {
    const ctor = class extends AudioNode {
      constructor(context, options) {
        checkContext(context, name);
        super(TOKEN);
        init(this, context, nodeOptions(options));
      }
    };
    Object.defineProperty(ctor, "name", { value: name });
    defineParams(ctor, params);
    tag(ctor, name);
    return ctor;
  }
  function simpleInit(kind, extra) {
    return function (node, context, options) {
      initNode(node, context, kind, options);
      if (extra) extra(node, options);
    };
  }

  // Scheduled sources.
  class AudioScheduledSourceNode extends AudioNode {
    start(when) {
      const st = P.get(this);
      if (st.started) throw domError("InvalidStateError", "Cannot call start more than once.");
      when = when === undefined ? 0 : checkTime(when, "when");
      st.started = true;
      nativeJson("node.start", { ctx: P.get(st.ctx).id, node: st.id, when });
    }
    stop(when) {
      const st = P.get(this);
      if (!st.started) throw domError("InvalidStateError", "cannot call stop without calling start first.");
      when = when === undefined ? 0 : checkTime(when, "when");
      nativeJson("node.stop", { ctx: P.get(st.ctx).id, node: st.id, when });
    }
  }
  tag(AudioScheduledSourceNode, "AudioScheduledSourceNode");
  defineHandler(AudioScheduledSourceNode.prototype, "ended");

  function sourceClass(name, kind, params, init) {
    const ctor = class extends AudioScheduledSourceNode {
      constructor(context, options) {
        checkContext(context, name);
        super(TOKEN);
        init(this, context, nodeOptions(options));
      }
    };
    Object.defineProperty(ctor, "name", { value: name });
    defineParams(ctor, params);
    tag(ctor, name);
    return ctor;
  }

  const GainNode = createNodeClass("GainNode", "gain", ["gain"], simpleInit("gain"));
  const DelayNode = createNodeClass("DelayNode", "delay", ["delayTime"], function (node, context, options) {
    if (options.maxDelayTime === undefined) options.maxDelayTime = 1;
    if (!(options.maxDelayTime > 0 && options.maxDelayTime < 180)) throw domError("NotSupportedError", "maxDelayTime must be in (0, 180).");
    initNode(node, context, "delay", options);
  });
  const StereoPannerNode = createNodeClass("StereoPannerNode", "stereoPanner", ["pan"], simpleInit("stereoPanner"));
  const DynamicsCompressorNode = createNodeClass("DynamicsCompressorNode", "compressor", ["threshold", "knee", "ratio", "attack", "release"], simpleInit("compressor"));
  Object.defineProperty(DynamicsCompressorNode.prototype, "reduction", {
    enumerable: true, configurable: true,
    get() { const st = P.get(this); return nativeJson("node.get", { ctx: P.get(st.ctx).id, node: st.id, prop: "reduction" }); },
  });

  const BiquadFilterNode = createNodeClass("BiquadFilterNode", "biquad", ["frequency", "detune", "Q", "gain"], function (node, context, options) {
    initNode(node, context, "biquad", options);
    P.get(node).type = options.type || "lowpass";
  });
  defineProp(BiquadFilterNode, "type", "type");
  BiquadFilterNode.prototype.getFrequencyResponse = function (frequencyHz, magResponse, phaseResponse) {
    const st = P.get(this);
    if (frequencyHz.length !== magResponse.length || frequencyHz.length !== phaseResponse.length) {
      throw domError("InvalidAccessError", "The arrays provided must be of equal length.");
    }
    const out = floatsOf(native("response", { ctx: P.get(st.ctx).id, node: st.id }, Float32ArrayCtor.from(frequencyHz)));
    const n = frequencyHz.length;
    magResponse.set(out.subarray(0, n));
    phaseResponse.set(out.subarray(n, 2 * n));
  };

  const IIRFilterNode = createNodeClass("IIRFilterNode", "iir", [], function (node, context, options) {
    if (!options.feedforward || !options.feedback) throw new TypeError("feedforward and feedback are required.");
    const ff = Array.from(options.feedforward, Number);
    const fb = Array.from(options.feedback, Number);
    if (ff.length < 1 || ff.length > 20 || fb.length < 1 || fb.length > 20) throw domError("NotSupportedError", "The filter coefficient arrays must have 1 to 20 values.");
    if (fb[0] === 0) throw domError("InvalidStateError", "The first feedback coefficient cannot be zero.");
    if (ff.every((v) => v === 0)) throw domError("InvalidStateError", "At least one feedforward coefficient must be non-zero.");
    initNode(node, context, "iir", { feedforward: ff, feedback: fb });
  });
  IIRFilterNode.prototype.getFrequencyResponse = BiquadFilterNode.prototype.getFrequencyResponse;

  const WaveShaperNode = createNodeClass("WaveShaperNode", "waveShaper", [], function (node, context, options) {
    const o = Object.assign({}, options);
    if (o.curve) o.curve = Array.from(o.curve, Number);
    initNode(node, context, "waveShaper", o);
    const st = P.get(node);
    st.curve = options.curve ? Float32ArrayCtor.from(options.curve) : null;
    st.oversample = options.oversample || "none";
  });
  Object.defineProperty(WaveShaperNode.prototype, "curve", {
    enumerable: true, configurable: true,
    get() { return P.get(this).curve; },
    set(v) {
      const st = P.get(this);
      if (v === null || v === undefined) { st.curve = null; return; }
      const curve = Float32ArrayCtor.from(v);
      nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "curve", value: true }, curve);
      st.curve = curve;
    },
  });
  defineProp(WaveShaperNode, "oversample", "oversample");

  const ConvolverNode = createNodeClass("ConvolverNode", "convolver", [], function (node, context, options) {
    const o = Object.assign({}, options);
    let bytes;
    if (o.buffer) {
      const d = bufferDescription(o.buffer);
      o.buffer = d.description;
      bytes = d.bytes;
    }
    initNode(node, context, "convolver", o, bytes);
    const st = P.get(node);
    st.buffer = options.buffer || null;
    st.normalize = !options.disableNormalization;
  });
  Object.defineProperty(ConvolverNode.prototype, "buffer", {
    enumerable: true, configurable: true,
    get() { return P.get(this).buffer; },
    set(v) {
      const st = P.get(this);
      if (v === null || v === undefined) {
        nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "buffer", value: null });
        st.buffer = null;
        return;
      }
      if (!(v instanceof AudioBuffer)) throw new TypeError("The provided value is not of type 'AudioBuffer'.");
      const d = bufferDescription(v);
      nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "buffer", value: d.description }, d.bytes);
      st.buffer = v;
    },
  });
  defineProp(ConvolverNode, "normalize", "normalize", Boolean);

  const AnalyserNode = createNodeClass("AnalyserNode", "analyser", [], function (node, context, options) {
    initNode(node, context, "analyser", options);
  });
  function analyserRead(node, kind, array, limit) {
    const st = P.get(node);
    const count = Math.min(array.length, limit);
    if (count === 0) return;
    const out = native("analyser", { ctx: P.get(st.ctx).id, node: st.id, kind, length: count });
    array.set(kind.startsWith("float") ? floatsOf(out) : out.subarray(0, count));
  }
  function analyserNumber(node, prop) {
    const st = P.get(node);
    return nativeJson("node.get", { ctx: P.get(st.ctx).id, node: st.id, prop });
  }
  Object.defineProperties(AnalyserNode.prototype, {
    fftSize: {
      enumerable: true, configurable: true,
      get() { return analyserNumber(this, "fftSize"); },
      set(v) { const st = P.get(this); nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "fftSize", value: v >>> 0 }); },
    },
    frequencyBinCount: { enumerable: true, configurable: true, get() { return analyserNumber(this, "frequencyBinCount"); } },
    minDecibels: {
      enumerable: true, configurable: true,
      get() { return P.get(this).minDecibels === undefined ? -100 : P.get(this).minDecibels; },
      set(v) { const st = P.get(this); v = +v; nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "minDecibels", value: v }); st.minDecibels = v; },
    },
    maxDecibels: {
      enumerable: true, configurable: true,
      get() { return P.get(this).maxDecibels === undefined ? -30 : P.get(this).maxDecibels; },
      set(v) { const st = P.get(this); v = +v; nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "maxDecibels", value: v }); st.maxDecibels = v; },
    },
    smoothingTimeConstant: {
      enumerable: true, configurable: true,
      get() { return P.get(this).smoothing === undefined ? 0.8 : P.get(this).smoothing; },
      set(v) { const st = P.get(this); v = +v; nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "smoothingTimeConstant", value: v }); st.smoothing = v; },
    },
    getFloatTimeDomainData: { value(a) { analyserRead(this, "floatTime", a, this.fftSize); }, writable: true, configurable: true, enumerable: true },
    getByteTimeDomainData: { value(a) { analyserRead(this, "byteTime", a, this.fftSize); }, writable: true, configurable: true, enumerable: true },
    getFloatFrequencyData: { value(a) { analyserRead(this, "floatFrequency", a, this.frequencyBinCount); }, writable: true, configurable: true, enumerable: true },
    getByteFrequencyData: { value(a) { analyserRead(this, "byteFrequency", a, this.frequencyBinCount); }, writable: true, configurable: true, enumerable: true },
  });

  const ChannelSplitterNode = createNodeClass("ChannelSplitterNode", "splitter", [], function (node, context, options) {
    if (options.numberOfOutputs === undefined) options.numberOfOutputs = 6;
    if (options.numberOfOutputs < 1 || options.numberOfOutputs > 32) throw domError("IndexSizeError", "numberOfOutputs is out of range [1, 32].");
    initNode(node, context, "splitter", options);
  });
  const ChannelMergerNode = createNodeClass("ChannelMergerNode", "merger", [], function (node, context, options) {
    if (options.numberOfInputs === undefined) options.numberOfInputs = 6;
    if (options.numberOfInputs < 1 || options.numberOfInputs > 32) throw domError("IndexSizeError", "numberOfInputs is out of range [1, 32].");
    initNode(node, context, "merger", options);
  });

  const PannerNode = createNodeClass("PannerNode", "panner",
    ["positionX", "positionY", "positionZ", "orientationX", "orientationY", "orientationZ"],
    function (node, context, options) {
      initNode(node, context, "panner", options);
      const st = P.get(node);
      st.panningModel = options.panningModel || "equalpower";
      st.distanceModel = options.distanceModel || "inverse";
      st.refDistance = options.refDistance === undefined ? 1 : options.refDistance;
      st.maxDistance = options.maxDistance === undefined ? 10000 : options.maxDistance;
      st.rolloffFactor = options.rolloffFactor === undefined ? 1 : options.rolloffFactor;
      st.coneInnerAngle = options.coneInnerAngle === undefined ? 360 : options.coneInnerAngle;
      st.coneOuterAngle = options.coneOuterAngle === undefined ? 360 : options.coneOuterAngle;
      st.coneOuterGain = options.coneOuterGain === undefined ? 0 : options.coneOuterGain;
    });
  defineProp(PannerNode, "panningModel", "panningModel", String);
  defineProp(PannerNode, "distanceModel", "distanceModel", String);
  for (const k of ["refDistance", "maxDistance", "rolloffFactor", "coneInnerAngle", "coneOuterAngle", "coneOuterGain"]) {
    defineProp(PannerNode, k, k, (v) => toNumber(v, k));
  }
  PannerNode.prototype.setPosition = function (x, y, z) {
    this.positionX.value = x; this.positionY.value = y; this.positionZ.value = z;
  };
  PannerNode.prototype.setOrientation = function (x, y, z) {
    this.orientationX.value = x; this.orientationY.value = y; this.orientationZ.value = z;
  };

  const ConstantSourceNode = sourceClass("ConstantSourceNode", "constantSource", ["offset"], simpleInit("constantSource"));

  const OscillatorNode = sourceClass("OscillatorNode", "oscillator", ["frequency", "detune"], function (node, context, options) {
    const o = Object.assign({}, options);
    if (o.periodicWave) { o.periodicWave = P.get(o.periodicWave).id; o.type = "custom"; }
    initNode(node, context, "oscillator", o);
    P.get(node).type = options.periodicWave ? "custom" : (options.type || "sine");
  });
  Object.defineProperty(OscillatorNode.prototype, "type", {
    enumerable: true, configurable: true,
    get() { return P.get(this).type; },
    set(v) {
      v = String(v);
      if (v === "custom") throw domError("InvalidStateError", "'type' cannot be set directly to 'custom'. Use setPeriodicWave() to create a custom Oscillator type.");
      const st = P.get(this);
      nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "type", value: v });
      st.type = v;
    },
  });
  OscillatorNode.prototype.setPeriodicWave = function (wave) {
    if (!(wave instanceof PeriodicWave)) throw new TypeError("The provided value is not of type 'PeriodicWave'.");
    const st = P.get(this);
    nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "periodicWave", value: P.get(wave).id });
    st.type = "custom";
  };

  const AudioBufferSourceNode = sourceClass("AudioBufferSourceNode", "bufferSource", ["playbackRate", "detune"], function (node, context, options) {
    const o = Object.assign({}, options);
    let bytes;
    if (o.buffer) {
      const d = bufferDescription(o.buffer);
      o.buffer = d.description;
      bytes = d.bytes;
    }
    initNode(node, context, "bufferSource", o, bytes);
    const st = P.get(node);
    st.buffer = options.buffer || null;
    st.loop = !!options.loop;
    st.loopStart = options.loopStart || 0;
    st.loopEnd = options.loopEnd || 0;
  });
  Object.defineProperty(AudioBufferSourceNode.prototype, "buffer", {
    enumerable: true, configurable: true,
    get() { return P.get(this).buffer; },
    set(v) {
      const st = P.get(this);
      if (v === null || v === undefined) {
        nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "buffer", value: null });
        st.buffer = null;
        return;
      }
      if (!(v instanceof AudioBuffer)) throw new TypeError("The provided value is not of type 'AudioBuffer'.");
      if (st.bufferAssigned) throw domError("InvalidStateError", "Cannot set buffer after it has been already been set.");
      const d = bufferDescription(v);
      nativeJson("node.set", { ctx: P.get(st.ctx).id, node: st.id, prop: "buffer", value: d.description }, d.bytes);
      st.buffer = v;
      st.bufferAssigned = true;
    },
  });
  defineProp(AudioBufferSourceNode, "loop", "loop", Boolean);
  defineProp(AudioBufferSourceNode, "loopStart", "loopStart", (v) => toNumber(v, "loopStart"));
  defineProp(AudioBufferSourceNode, "loopEnd", "loopEnd", (v) => toNumber(v, "loopEnd"));
  AudioBufferSourceNode.prototype.start = function (when, offset, duration) {
    const st = P.get(this);
    if (st.started) throw domError("InvalidStateError", "Cannot call start more than once.");
    const args = { ctx: P.get(st.ctx).id, node: st.id, when: when === undefined ? 0 : checkTime(when, "when") };
    if (offset !== undefined) args.offset = checkTime(offset, "offset");
    if (duration !== undefined) args.duration = checkTime(duration, "duration");
    st.started = true;
    nativeJson("node.start", args);
  };

  // ---- PeriodicWave ----------------------------------------------------------------
  class PeriodicWave {
    constructor(context, options) {
      checkContext(context, "PeriodicWave");
      options = options || {};
      const real = options.real ? Array.from(options.real, Number) : undefined;
      const imag = options.imag ? Array.from(options.imag, Number) : undefined;
      if (real && imag && real.length !== imag.length) throw domError("IndexSizeError", "real and imag must have the same length.");
      if ((real && real.length < 2) || (imag && imag.length < 2)) throw domError("IndexSizeError", "The array length must be at least 2.");
      const info = nativeJson("ctx.wave", { ctx: P.get(context).id, real: real || null, imag: imag || null, disableNormalization: !!options.disableNormalization });
      P.set(this, { id: info.id });
    }
  }
  tag(PeriodicWave, "PeriodicWave");

  // ---- AudioListener / destination ---------------------------------------------------
  class AudioListener {
    constructor(token, context) {
      if (token !== TOKEN) throw new TypeError("Illegal constructor");
      const info = nativeJson("node.create", { ctx: P.get(context).id, kind: "listener", options: {} });
      const params = {};
      for (const name of Object.keys(info.params)) params[name] = null;
      P.set(this, { ctx: context, id: info.id, info, params });
      for (const name of Object.keys(info.params)) params[name] = new AudioParam(TOKEN, this, name, info.params[name]);
    }
    setPosition(x, y, z) { this.positionX.value = x; this.positionY.value = y; this.positionZ.value = z; }
    setOrientation(x, y, z, xUp, yUp, zUp) {
      this.forwardX.value = x; this.forwardY.value = y; this.forwardZ.value = z;
      this.upX.value = xUp; this.upY.value = yUp; this.upZ.value = zUp;
    }
  }
  defineParams(AudioListener, ["positionX", "positionY", "positionZ", "forwardX", "forwardY", "forwardZ", "upX", "upY", "upZ"]);
  tag(AudioListener, "AudioListener");

  class AudioDestinationNode extends AudioNode {
    constructor(token, context) {
      super(token);
      const cst = P.get(context);
      const info = { numberOfInputs: 1, numberOfOutputs: 0, channelCount: cst.offline ? cst.channels : 2, channelCountMode: "explicit", channelInterpretation: "speakers", params: {} };
      P.set(this, { ctx: context, id: 0, info, params: {} });
      cst.nodes.set(0, new WeakRefCtor(this));
    }
    get maxChannelCount() { const cst = P.get(P.get(this).ctx); return cst.offline ? cst.channels : 2; }
    set channelCount(v) {
      v = v >>> 0;
      const cst = P.get(P.get(this).ctx);
      if (v !== (cst.offline ? cst.channels : 2) && (cst.offline || v < 1 || v > 2)) throw domError("IndexSizeError", "The channel count is not supported.");
    }
    get channelCount() { return P.get(this).info.channelCount; }
  }
  tag(AudioDestinationNode, "AudioDestinationNode");

  // ---- Contexts ------------------------------------------------------------------------
  class BaseAudioContext extends global.EventTarget {
    constructor(token) {
      if (token !== TOKEN) throw new TypeError("Illegal constructor");
      super();
    }
    get destination() { return P.get(this).destination; }
    get listener() {
      const st = P.get(this);
      if (!st.listener) st.listener = new AudioListener(TOKEN, this);
      return st.listener;
    }
    get sampleRate() { return P.get(this).sampleRate; }
    get currentTime() {
      const st = P.get(this);
      try { return nativeJson("ctx.info", { ctx: st.id }).currentTime; } catch (e) { return st.endTime || 0; }
    }
    get state() {
      const st = P.get(this);
      if (st.closed || st.lastState === "closed") return "closed";
      try { return nativeJson("ctx.info", { ctx: st.id }).state; } catch (e) { return "closed"; }
    }
    get audioWorklet() {
      const st = P.get(this);
      if (!st.worklet) st.worklet = new AudioWorklet(TOKEN, this);
      return st.worklet;
    }
    createBuffer(numberOfChannels, length, sampleRate) {
      if (arguments.length < 3) throw new TypeError("Failed to execute 'createBuffer' on 'BaseAudioContext': 3 arguments required.");
      return new AudioBuffer({ numberOfChannels, length, sampleRate });
    }
    decodeAudioData(audioData, successCallback, errorCallback) {
      const st = P.get(this);
      if (!(audioData instanceof ArrayBufferCtor)) {
        return PromiseCtor.reject(new TypeError("Failed to execute 'decodeAudioData' on 'BaseAudioContext': parameter 1 is not of type 'ArrayBuffer'."));
      }
      if (st.closed) return PromiseCtor.reject(domError("InvalidStateError", "Cannot decode audio data on a closed context."));
      const request = nextRequest++;
      return new PromiseCtor(function (resolve, reject) {
        decodes.set(request, { resolve, reject, success: successCallback, error: errorCallback });
        busy++;
        try {
          native("ctx.decode", { ctx: st.id, req: request }, new Uint8ArrayCtor(audioData));
          if (typeof audioData.transfer === "function") { try { audioData.transfer(); } catch (e) { /* not detachable */ } }
        } catch (e) {
          decodes.delete(request);
          busy--;
          reject(e);
        }
        schedulePump();
      });
    }
    createBufferSource() { return new AudioBufferSourceNode(this); }
    createConstantSource() { return new ConstantSourceNode(this); }
    createGain() { return new GainNode(this); }
    createDelay(maxDelayTime) { return new DelayNode(this, maxDelayTime === undefined ? {} : { maxDelayTime }); }
    createBiquadFilter() { return new BiquadFilterNode(this); }
    createIIRFilter(feedforward, feedback) { return new IIRFilterNode(this, { feedforward, feedback }); }
    createWaveShaper() { return new WaveShaperNode(this); }
    createPanner() { return new PannerNode(this); }
    createStereoPanner() { return new StereoPannerNode(this); }
    createConvolver() { return new ConvolverNode(this); }
    createDynamicsCompressor() { return new DynamicsCompressorNode(this); }
    createAnalyser() { return new AnalyserNode(this); }
    createOscillator() { return new OscillatorNode(this); }
    createChannelSplitter(numberOfOutputs) { return new ChannelSplitterNode(this, numberOfOutputs === undefined ? {} : { numberOfOutputs }); }
    createChannelMerger(numberOfInputs) { return new ChannelMergerNode(this, numberOfInputs === undefined ? {} : { numberOfInputs }); }
    createPeriodicWave(real, imag, constraints) {
      return new PeriodicWave(this, { real, imag, disableNormalization: constraints && constraints.disableNormalization });
    }
    createScriptProcessor(bufferSize, numberOfInputChannels, numberOfOutputChannels) {
      return new ScriptProcessorNode(this, {
        bufferSize: bufferSize === undefined ? 0 : bufferSize,
        numberOfInputChannels: numberOfInputChannels === undefined ? 2 : numberOfInputChannels,
        numberOfOutputChannels: numberOfOutputChannels === undefined ? 2 : numberOfOutputChannels,
      });
    }
  }
  tag(BaseAudioContext, "BaseAudioContext");
  defineHandler(BaseAudioContext.prototype, "statechange");

  function workletWorker(cst) {
    return cst.worklet ? P.get(cst.worklet).worker : null;
  }
  function stopWorklet(cst) {
    const worker = workletWorker(cst);
    if (!worker) return;
    try { worker.terminate(); } catch (e) { /* gone */ }
    P.get(cst.worklet).worker = null;
  }

  function registerContext(ctx, info, extra) {
    const st = Object.assign({
      isContext: true, id: info.id, sampleRate: info.sampleRate, lastState: info.state,
      nodes: new MapCtor(), closed: false, registered: new global.Set(), scriptProcessors: 0, offlineRendering: false,
    }, extra);
    P.set(ctx, st);
    contexts.set(info.id, ctx);
    st.destination = new AudioDestinationNode(TOKEN, ctx);
    schedulePump();
  }

  class AudioContext extends BaseAudioContext {
    constructor(options) {
      super(TOKEN);
      options = options || {};
      let sampleRate;
      if (options.sampleRate !== undefined) {
        sampleRate = +options.sampleRate;
        if (!(sampleRate >= 3000 && sampleRate <= 768000)) throw domError("NotSupportedError", "The sample rate provided (" + sampleRate + ") is outside the range [3000, 768000].");
      }
      const info = nativeJson("ctx.new", { offline: false, sampleRate });
      registerContext(this, info, { offline: false, baseLatency: info.baseLatency, outputLatency: info.outputLatency, sinkId: "" });
    }
    get baseLatency() { return P.get(this).baseLatency; }
    get outputLatency() { return P.get(this).outputLatency; }
    get sinkId() { return P.get(this).sinkId; }
    getOutputTimestamp() {
      return { contextTime: this.currentTime, performanceTime: global.performance.now() };
    }
    setSinkId(sinkId) {
      const st = P.get(this);
      if (sinkId !== "" && sinkId !== st.sinkId && !(sinkId && sinkId.type === "none")) {
        return PromiseCtor.reject(domError("NotFoundError", "The device was not found."));
      }
      return PromiseCtor.resolve();
    }
    resume() {
      const st = P.get(this);
      if (st.closed) return PromiseCtor.reject(domError("InvalidStateError", "Cannot resume a closed AudioContext."));
      try { nativeJson("ctx.resume", { ctx: st.id }); } catch (e) { return PromiseCtor.reject(e); }
      schedulePump();
      return PromiseCtor.resolve();
    }
    suspend() {
      const st = P.get(this);
      if (st.closed) return PromiseCtor.reject(domError("InvalidStateError", "Cannot suspend a closed AudioContext."));
      try { nativeJson("ctx.suspend", { ctx: st.id }); } catch (e) { return PromiseCtor.reject(e); }
      schedulePump();
      return PromiseCtor.resolve();
    }
    close() {
      const st = P.get(this);
      if (st.closed) return PromiseCtor.reject(domError("InvalidStateError", "Cannot close a closed AudioContext."));
      st.closed = true;
      try { nativeJson("ctx.close", { ctx: st.id }); } catch (e) { return PromiseCtor.reject(e); }
      if (workletWorker(st)) { try { native("wl.shutdown", { ctx: st.id }); } catch (e) { /* gone */ } }
      schedulePump();
      return PromiseCtor.resolve();
    }
    createMediaElementSource(mediaElement) { return new MediaElementAudioSourceNode(this, { mediaElement }); }
    createMediaStreamSource(mediaStream) { return new MediaStreamAudioSourceNode(this, { mediaStream }); }
    createMediaStreamTrackSource(mediaStreamTrack) { return new MediaStreamTrackAudioSourceNode(this, { mediaStreamTrack }); }
    createMediaStreamDestination() { return new MediaStreamAudioDestinationNode(this); }
  }
  tag(AudioContext, "AudioContext");

  class OfflineAudioContext extends BaseAudioContext {
    constructor(a, b, c) {
      super(TOKEN);
      let options;
      if (a !== null && typeof a === "object") options = a;
      else options = { numberOfChannels: a, length: b, sampleRate: c };
      if (options.length === undefined || options.sampleRate === undefined) throw new TypeError("Failed to construct 'OfflineAudioContext': length and sampleRate are required.");
      const channels = options.numberOfChannels === undefined ? 1 : options.numberOfChannels >>> 0;
      const length = options.length >>> 0;
      const sampleRate = +options.sampleRate;
      if (channels < 1 || channels > 32) throw domError("NotSupportedError", "The number of channels provided (" + channels + ") is outside the range [1, 32].");
      if (length < 1) throw domError("NotSupportedError", "The number of frames provided (" + length + ") is less than or equal to the minimum bound (0).");
      if (!(sampleRate >= 3000 && sampleRate <= 768000)) throw domError("NotSupportedError", "The sample rate provided (" + sampleRate + ") is outside the range [3000, 768000].");
      const info = nativeJson("ctx.new", { offline: true, channels, length, sampleRate });
      registerContext(this, info, { offline: true, channels, length, rendering: false });
    }
    get length() { return P.get(this).length; }
    startRendering() {
      const st = P.get(this);
      if (st.rendering) return PromiseCtor.reject(domError("InvalidStateError", "Cannot call startRendering more than once."));
      st.rendering = true;
      return new PromiseCtor(function (resolve, reject) {
        st.renderResolve = resolve;
        try {
          native("ctx.render", { ctx: st.id });
        } catch (e) { reject(e); return; }
        st.offlineRendering = true;
        st.lastState = "running";
        busy++;
        schedulePump();
      });
    }
    resume() { return PromiseCtor.reject(domError("InvalidStateError", "Cannot resume an OfflineAudioContext that is not suspended.")); }
    suspend() { return PromiseCtor.reject(domError("NotSupportedError", "OfflineAudioContext.suspend() is not supported yet.")); }
  }
  tag(OfflineAudioContext, "OfflineAudioContext");
  defineHandler(OfflineAudioContext.prototype, "complete");

  // ---- ScriptProcessorNode (deprecated) ------------------------------------------------------
  class AudioProcessingEvent extends global.Event {
    constructor(type, init) {
      super(type);
      Object.defineProperty(this, "playbackTime", { value: init.playbackTime, enumerable: true });
      Object.defineProperty(this, "inputBuffer", { value: init.inputBuffer, enumerable: true });
      Object.defineProperty(this, "outputBuffer", { value: init.outputBuffer, enumerable: true });
    }
  }
  tag(AudioProcessingEvent, "AudioProcessingEvent");

  const ScriptProcessorNode = createNodeClass("ScriptProcessorNode", "scriptProcessor", [], function (node, context, options) {
    const size = options.bufferSize || 4096;
    if ([256, 512, 1024, 2048, 4096, 8192, 16384].indexOf(size) < 0) throw domError("IndexSizeError", "bufferSize must be 256, 512, 1024, 2048, 4096, 8192 or 16384.");
    if (options.numberOfInputChannels === 0 && options.numberOfOutputChannels === 0) throw domError("IndexSizeError", "The number of input and output channels cannot both be zero.");
    initNode(node, context, "scriptProcessor", { bufferSize: size, numberOfInputChannels: options.numberOfInputChannels, numberOfOutputChannels: options.numberOfOutputChannels });
    P.get(node).bufferSize = size;
    P.get(context).scriptProcessors++;
  });
  Object.defineProperty(ScriptProcessorNode.prototype, "bufferSize", { enumerable: true, configurable: true, get() { return P.get(this).bufferSize; } });
  defineHandler(ScriptProcessorNode.prototype, "audioprocess");
  function runScriptProcess(ctx, e) {
    const st = P.get(ctx);
    const node = nodeOf(ctx, e.node);
    if (!node) { try { native("script.done", { ctx: st.id, token: e.token }); } catch (x) { /* expired */ } return; }
    try {
      const inputBuffer = e.inputChannels > 0
        ? bufferFromBytes(e.inputChannels, e.length, e.rate, floatsOf(native("script.input", { ctx: st.id, token: e.token })))
        : new AudioBuffer({ numberOfChannels: 1, length: e.length, sampleRate: e.rate });
      const outputBuffer = new AudioBuffer({ numberOfChannels: Math.max(1, e.outputChannels), length: e.length, sampleRate: e.rate });
      node.dispatchEvent(new AudioProcessingEvent("audioprocess", { playbackTime: e.playbackTime, inputBuffer, outputBuffer }));
      const d = bufferDescription(outputBuffer);
      native("script.output", { ctx: st.id, token: e.token }, d.bytes);
    } finally {
      try { native("script.done", { ctx: st.id, token: e.token }); } catch (x) { /* expired */ }
    }
  }

  // ---- Media sources and destination ------------------------------------------------------------
  let nextElementKey = 1;
  const elementKeys = new WeakMapCtor();
  const MediaElementAudioSourceNode = createNodeClass("MediaElementAudioSourceNode", "streamSource", [], function (node, context, options) {
    const element = options.mediaElement;
    if (!(global.HTMLMediaElement && element instanceof global.HTMLMediaElement)) throw new TypeError("The provided value is not of type 'HTMLMediaElement'.");
    if (elementKeys.has(element)) throw domError("InvalidStateError", "The HTMLMediaElement already has an associated MediaElementAudioSourceNode.");
    const key = "el:" + (nextElementKey++);
    elementKeys.set(element, key);
    // The media pipeline reads this key to push the element's decoded audio
    // to the graph instead of the speakers.
    Object.defineProperty(element, "__ariesAudioCaptureKey", { value: key, configurable: true, enumerable: false });
    if (typeof bridge.bindMediaElement === "function") bridge.bindMediaElement(element, key);
    initNode(node, context, "streamSource", { feedKey: key });
    P.get(node).element = element;
  });
  Object.defineProperty(MediaElementAudioSourceNode.prototype, "mediaElement", { enumerable: true, configurable: true, get() { return P.get(this).element; } });

  function streamSourceOptions(context, stream) {
    const tracks = stream.getAudioTracks();
    if (!tracks || tracks.length === 0) throw domError("InvalidStateError", "The MediaStream has no audio track.");
    const first = tracks[0];
    const destination = stream.__ariesWebAudioDestination;
    if (destination) {
      if (destination.ctx !== context) throw domError("InvalidAccessError", "Cannot connect a stream from a different context.");
      return { fromNode: destination.id };
    }
    return captureFeed(first);
  }
  function captureFeed(track) {
    const id = bridge.captureTrackId(track);
    if (!id) throw domError("InvalidStateError", "The MediaStreamTrack has no audio source.");
    const key = "track:" + id;
    native("capture.bind", { key, track: id });
    return { feedKey: key };
  }
  const MediaStreamAudioSourceNode = createNodeClass("MediaStreamAudioSourceNode", "streamSource", [], function (node, context, options) {
    const stream = options.mediaStream;
    if (!(global.MediaStream && stream instanceof global.MediaStream)) throw new TypeError("The provided value is not of type 'MediaStream'.");
    initNode(node, context, "streamSource", streamSourceOptions(context, stream));
    P.get(node).stream = stream;
  });
  Object.defineProperty(MediaStreamAudioSourceNode.prototype, "mediaStream", { enumerable: true, configurable: true, get() { return P.get(this).stream; } });
  const MediaStreamTrackAudioSourceNode = createNodeClass("MediaStreamTrackAudioSourceNode", "streamSource", [], function (node, context, options) {
    const track = options.mediaStreamTrack;
    if (!(global.MediaStreamTrack && track instanceof global.MediaStreamTrack) || track.kind !== "audio") throw domError("InvalidStateError", "The track must be an audio MediaStreamTrack.");
    initNode(node, context, "streamSource", captureFeed(track));
  });
  const MediaStreamAudioDestinationNode = createNodeClass("MediaStreamAudioDestinationNode", "streamDestination", [], function (node, context, options) {
    initNode(node, context, "streamDestination", options);
  });
  Object.defineProperty(MediaStreamAudioDestinationNode.prototype, "stream", {
    enumerable: true, configurable: true,
    get() {
      const st = P.get(this);
      if (!st.stream) {
        st.stream = new global.MediaStream();
        Object.defineProperty(st.stream, "__ariesWebAudioDestination", { value: { ctx: st.ctx, id: st.id }, enumerable: false });
      }
      return st.stream;
    },
  });

  // ---- AudioWorklet --------------------------------------------------------------------------------
  class AudioWorkletMessagePort extends global.EventTarget {
    constructor(token, node) {
      if (token !== TOKEN) throw new TypeError("Illegal constructor");
      super();
      P.set(this, { node });
    }
    postMessage(message) {
      const node = P.get(this).node;
      const nst = P.get(node);
      let text;
      try { text = JSONstringify(message === undefined ? null : message); } catch (e) { throw domError("DataCloneError", "The message could not be cloned."); }
      native("wl.port", { ctx: P.get(nst.ctx).id, node: nst.id, message: text });
    }
    start() {}
    close() {}
    _deliver(data) {
      const event = new global.MessageEvent("message", { data });
      this.dispatchEvent(event);
    }
  }
  tag(AudioWorkletMessagePort, "MessagePort");
  defineHandler(AudioWorkletMessagePort.prototype, "message");

  class AudioWorklet {
    constructor(token, context) {
      if (token !== TOKEN) throw new TypeError("Illegal constructor");
      P.set(this, { ctx: context, worker: null });
    }
    addModule(moduleURL) {
      const st = P.get(this);
      const cst = P.get(st.ctx);
      let href;
      try {
        href = new global.URL(String(moduleURL), (global.document && global.document.baseURI) || global.location.href).href;
      } catch (e) {
        return PromiseCtor.reject(domError("SyntaxError", "The module URL is invalid."));
      }
      if (cst.closed) return PromiseCtor.reject(domError("InvalidStateError", "The context is closed."));
      if (!st.worker) {
        // The worklet realm is a dedicated worker with its own thread and
        // isolate. Its name tells the realm which context it serves.
        const blob = new global.Blob(["/* Aries AudioWorklet realm */"], { type: "text/javascript" });
        const url = global.URL.createObjectURL(blob);
        try {
          st.worker = new global.Worker(url, { name: "aries-audio-worklet:" + cst.id });
        } catch (e) {
          global.URL.revokeObjectURL(url);
          return PromiseCtor.reject(domError("NotSupportedError", "AudioWorklet is not available."));
        }
        st.worker.onerror = function (event) {
          for (const [req, load] of moduleLoads) { moduleLoads.delete(req); busy--; load.reject(domError("AbortError", "The audio worklet failed to start.")); }
          if (event && event.preventDefault) event.preventDefault();
        };
      }
      const request = nextRequest++;
      return new PromiseCtor(function (resolve, reject) {
        moduleLoads.set(request, { resolve, reject });
        busy++;
        try { native("wl.module", { ctx: cst.id, req: request, url: href }); } catch (e) { moduleLoads.delete(request); busy--; reject(e); return; }
        schedulePump();
      });
    }
  }
  tag(AudioWorklet, "AudioWorklet");

  class AudioWorkletNode extends AudioNode {
    constructor(context, name, options) {
      checkContext(context, "AudioWorkletNode");
      super(TOKEN);
      options = nodeOptions(options);
      const cst = P.get(context);
      name = String(name);
      if (!cst.registered.has(name)) throw domError("InvalidStateError", "The node name '" + name + "' is not defined in AudioWorkletGlobalScope.");
      const numberOfInputs = options.numberOfInputs === undefined ? 1 : options.numberOfInputs >>> 0;
      const numberOfOutputs = options.numberOfOutputs === undefined ? 1 : options.numberOfOutputs >>> 0;
      if (numberOfInputs === 0 && numberOfOutputs === 0) throw domError("NotSupportedError", "Number of inputs and outputs cannot both be zero.");
      let outputChannelCount = options.outputChannelCount ? Array.from(options.outputChannelCount, (v) => v >>> 0) : undefined;
      if (outputChannelCount) {
        if (outputChannelCount.length !== numberOfOutputs) throw domError("IndexSizeError", "outputChannelCount length must equal numberOfOutputs.");
        if (outputChannelCount.some((c) => c < 1 || c > 32)) throw domError("NotSupportedError", "Invalid outputChannelCount entry.");
      }
      let processorOptions = null;
      if (options.processorOptions !== undefined) {
        try { processorOptions = JSONparse(JSONstringify(options.processorOptions)); } catch (e) { throw domError("DataCloneError", "processorOptions could not be cloned."); }
      }
      const info = initNode(this, context, "worklet", {
        name, numberOfInputs, numberOfOutputs, outputChannelCount: outputChannelCount || null,
        parameterData: options.parameterData || {}, processorOptions,
        channelCount: options.channelCount, channelCountMode: options.channelCountMode, channelInterpretation: options.channelInterpretation,
      });
      const st = P.get(this);
      st.port = new AudioWorkletMessagePort(TOKEN, this);
      st.parameters = new AudioParamMap(TOKEN, Object.keys(info.params).map((k) => [k, st.params[k]]));
    }
    get parameters() { return P.get(this).parameters; }
    get port() { return P.get(this).port; }
  }
  tag(AudioWorkletNode, "AudioWorkletNode");
  defineHandler(AudioWorkletNode.prototype, "processorerror");

  // ---- OfflineAudioCompletionEvent ----------------------------------------------------------------------
  class OfflineAudioCompletionEvent extends global.Event {
    constructor(type, init) {
      super(type);
      Object.defineProperty(this, "renderedBuffer", { value: init && init.renderedBuffer, enumerable: true });
    }
  }
  tag(OfflineAudioCompletionEvent, "OfflineAudioCompletionEvent");

  // ---- publish ---------------------------------------------------------------------------------------------
  const exported = {
    AudioBuffer, AudioParam, AudioParamMap, AudioNode, AudioScheduledSourceNode, AudioDestinationNode, AudioListener,
    BaseAudioContext, AudioContext, OfflineAudioContext, GainNode, DelayNode, StereoPannerNode, DynamicsCompressorNode,
    BiquadFilterNode, IIRFilterNode, WaveShaperNode, ConvolverNode, AnalyserNode, ChannelSplitterNode, ChannelMergerNode,
    PannerNode, ConstantSourceNode, OscillatorNode, AudioBufferSourceNode, PeriodicWave, ScriptProcessorNode,
    AudioProcessingEvent, OfflineAudioCompletionEvent, MediaElementAudioSourceNode, MediaStreamAudioSourceNode,
    MediaStreamTrackAudioSourceNode, MediaStreamAudioDestinationNode, AudioWorklet, AudioWorkletNode,
  };
  for (const name of Object.keys(exported)) define(name, exported[name]);
  define("webkitAudioContext", AudioContext);
  define("webkitOfflineAudioContext", OfflineAudioContext);

  // A page that goes away must not leave audio threads or worklet workers behind.
  global.addEventListener("pagehide", function () {
    for (const ctx of Array.from(contexts.values())) {
      const st = P.get(ctx);
      try { if (!st.offline && !st.closed) { st.closed = true; nativeJson("ctx.close", { ctx: st.id }); } } catch (e) { /* gone */ }
      stopWorklet(st);
    }
  });
})
