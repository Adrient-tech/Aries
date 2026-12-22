// AudioWorkletGlobalScope for Aries. Evaluated in the dedicated worker that
// `audioWorklet.addModule()` creates (its name is "aries-audio-worklet:<ctx>"),
// as a function (bridge, global). That worker has its own OS thread and V8
// isolate. The real-time graph hands it one 128-frame block at a time through
// the native queue (see aries-webaudio/src/worklet.rs); this file runs each
// processor's process() and returns the output. Messages through
// processor.port are JSON-cloned.
(function (bridge, global) {
  "use strict";

  const PREFIX = "aries-audio-worklet:";
  const realmName = String(global.name || "");
  if (realmName.indexOf(PREFIX) !== 0) return;
  const ctxId = +realmName.slice(PREFIX.length);

  const call = bridge.call;
  const JSONstringify = global.JSON.stringify;
  const JSONparse = global.JSON.parse;
  const Float32ArrayCtor = global.Float32Array;
  const MapCtor = global.Map;
  const setTimeoutRef = global.setTimeout.bind(global);
  const DOMExceptionCtor = global.DOMException;
  const now = global.performance.now.bind(global.performance);

  let rate = 48000;
  let frame = 0;
  let time = 0;
  const registry = new MapCtor(); // processor name -> constructor
  const instances = new MapCtor(); // node id -> { proc, shape, dead }
  let pendingPort = null;
  let stopped = false;

  function native(op, args, bytes) { return call(op, JSONstringify(Object.assign({ ctx: ctxId }, args)), bytes); }
  function nativeJson(op, args, bytes) { const r = native(op, args, bytes); return r === undefined ? null : JSONparse(r); }

  function readonly(name, getter) {
    Object.defineProperty(global, name, { get: getter, configurable: true, enumerable: true });
  }
  readonly("sampleRate", function () { return rate; });
  readonly("currentFrame", function () { return frame; });
  readonly("currentTime", function () { return time; });

  // The processor side of an AudioWorkletNode's port.
  class ProcessorPort {
    constructor(node) {
      this._node = node;
      this._listeners = [];
      this.onmessage = null;
      this.onmessageerror = null;
    }
    postMessage(message) {
      let text;
      try { text = JSONstringify(message === undefined ? null : message); } catch (e) { throw new DOMExceptionCtor("The message could not be cloned.", "DataCloneError"); }
      native("wl.post", { node: this._node, message: text });
    }
    addEventListener(type, listener) { if (type === "message" && typeof listener === "function") this._listeners.push(listener); }
    removeEventListener(type, listener) { const i = this._listeners.indexOf(listener); if (type === "message" && i >= 0) this._listeners.splice(i, 1); }
    start() {}
    close() {}
    _deliver(data) {
      const event = { type: "message", data, target: this };
      if (typeof this.onmessage === "function") this.onmessage(event);
      for (const l of this._listeners.slice()) l.call(this, event);
    }
  }

  class AudioWorkletProcessor {
    constructor() {
      if (pendingPort === null) throw new TypeError("Illegal constructor");
      Object.defineProperty(this, "port", { value: pendingPort, enumerable: true });
      pendingPort = null;
    }
  }

  function registerProcessor(name, processorCtor) {
    if (typeof name !== "string" || name === "") throw new DOMExceptionCtor("The processor name must not be empty.", "NotSupportedError");
    if (registry.has(name)) throw new DOMExceptionCtor("A processor with name '" + name + "' is already registered.", "NotSupportedError");
    if (typeof processorCtor !== "function") throw new TypeError("The processor constructor must be a function.");
    const proto = processorCtor.prototype;
    if (proto === null || typeof proto !== "object") throw new TypeError("The processor constructor has no prototype object.");
    if (typeof proto.process !== "function") throw new TypeError("The processor prototype has no process() method.");
    const descriptors = [];
    const list = processorCtor.parameterDescriptors;
    if (list !== undefined && list !== null) {
      const seen = new global.Set();
      for (const d of list) {
        const pname = String(d.name);
        if (seen.has(pname)) throw new DOMExceptionCtor("Duplicate AudioParam name '" + pname + "'.", "NotSupportedError");
        seen.add(pname);
        descriptors.push({
          name: pname,
          defaultValue: d.defaultValue === undefined ? 0 : +d.defaultValue,
          minValue: d.minValue === undefined ? -3.4028234663852886e38 : +d.minValue,
          maxValue: d.maxValue === undefined ? 3.4028234663852886e38 : +d.maxValue,
          automationRate: d.automationRate === "k-rate" ? "k-rate" : "a-rate",
        });
      }
    }
    registry.set(name, processorCtor);
    native("wl.register", { name, descriptors });
  }

  Object.defineProperty(global, "AudioWorkletProcessor", { value: AudioWorkletProcessor, writable: true, configurable: true });
  Object.defineProperty(global, "registerProcessor", { value: registerProcessor, writable: true, configurable: true });

  function reportError(node, error) {
    try { native("wl.error", { node, message: String(error && error.message ? error.message : error) }); } catch (e) { /* page is gone */ }
  }

  function construct(msg) {
    const Ctor = registry.get(msg.name);
    if (!Ctor) { reportError(msg.node, "The processor is not registered."); return; }
    const options = JSONparse(msg.options);
    const numberOfInputs = options.numberOfInputs;
    const numberOfOutputs = options.numberOfOutputs;
    let outputs = options.outputChannelCount;
    const port = new ProcessorPort(msg.node);
    pendingPort = port;
    let proc;
    try {
      proc = new Ctor({
        numberOfInputs, numberOfOutputs,
        outputChannelCount: outputs || undefined,
        processorOptions: options.processorOptions === null ? undefined : options.processorOptions,
      });
    } catch (e) {
      pendingPort = null;
      reportError(msg.node, e);
      return;
    }
    pendingPort = null;
    instances.set(msg.node, { proc, port, numberOfInputs, numberOfOutputs, outputs, dead: false });
  }

  function outputShape(inst, inputChannels) {
    if (inst.outputs) return inst.outputs;
    if (inst.numberOfInputs === 1 && inst.numberOfOutputs === 1) return [Math.max(1, inputChannels[0] || 1)];
    const shape = [];
    for (let i = 0; i < inst.numberOfOutputs; i++) shape.push(1);
    return shape;
  }

  function processBlock(header, bytes) {
    const h = JSONparse(header);
    const inst = instances.get(h.node);
    if (!inst) return;
    rate = h.rate; frame = h.frame; time = h.time;
    const frames = h.frames;
    const floats = new Float32ArrayCtor(bytes.buffer, bytes.byteOffset, bytes.byteLength >> 2);
    let offset = 0;
    const inputs = [];
    for (const channels of h.inputs) {
      const input = [];
      for (let c = 0; c < channels; c++) { input.push(floats.subarray(offset, offset + frames)); offset += frames; }
      inputs.push(input);
    }
    const params = {};
    for (const p of h.params) { params[p.name] = floats.subarray(offset, offset + p.length); offset += p.length; }
    const shape = outputShape(inst, h.inputs);
    const outputs = shape.map(function (channels) {
      const output = [];
      for (let c = 0; c < channels; c++) output.push(new Float32ArrayCtor(frames));
      return output;
    });
    let keep = true;
    if (!inst.dead) {
      try {
        keep = !!inst.proc.process(inputs, outputs, params);
      } catch (e) {
        inst.dead = true;
        keep = false;
        reportError(h.node, e);
        for (const output of outputs) for (const channel of output) channel.fill(0);
      }
    } else {
      keep = false;
    }
    let total = 0;
    for (const channels of shape) total += channels * frames;
    const packed = new Float32ArrayCtor(total);
    let at = 0;
    for (const output of outputs) for (const channel of output) { packed.set(channel, at); at += frames; }
    native("wl.out", { node: h.node, keep, frames, outputs: shape }, packed);
  }

  function loadModule(msg) {
    // Dynamic import so more than one module can join the same global scope.
    import(msg.url).then(
      function () { native("wl.loaded", { req: msg.req, ok: true }); },
      function (error) { native("wl.loaded", { req: msg.req, ok: false, error: String(error && error.message ? error.message : error) }); }
    );
  }

  // Works in slices so the worker's event loop (module loading, timers) keeps running.
  function tick() {
    if (stopped) return;
    const end = now() + 40;
    try {
      while (now() < end) {
        const reply = call("wl.next", JSONstringify({ ctx: ctxId, timeout: 5 }));
        if (typeof reply === "string") {
          const msg = JSONparse(reply);
          if (msg === null) break;
          switch (msg.t) {
            case "construct": construct(msg); break;
            case "port": { const inst = instances.get(msg.node); if (inst) inst.port._deliver(JSONparse(msg.message)); break; }
            case "destroy": instances.delete(msg.node); break;
            case "module": loadModule(msg); break;
            case "shutdown": stopped = true; instances.clear(); if (typeof global.close === "function") global.close(); return;
            default: break;
          }
        } else if (reply) {
          processBlock(reply[0], reply[1]);
        }
      }
    } catch (e) {
      // The context was released; there is nothing left to serve.
      stopped = true;
      return;
    }
    setTimeoutRef(tick, 0);
  }
  setTimeoutRef(tick, 0);
})
