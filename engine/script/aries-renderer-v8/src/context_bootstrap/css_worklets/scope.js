// PaintWorkletGlobalScope and LayoutWorkletGlobalScope for Aries. Evaluated
// as a function (bridge, global) in the dedicated worker that
// `CSS.paintWorklet.addModule()` / `CSS.layoutWorklet.addModule()` creates. Its
// name is "aries-css-worklet:<paint|layout>:<document id>". The worker has its
// own thread and V8 isolate. The page-side store (store.rs) hands it module
// loads, paint requests and layout requests through the native queue; this file
// runs the registered classes and returns their result.
//
//   paint:  registerPaint(), PaintRenderingContext2D, PaintSize,
//           devicePixelRatio. Pixels are drawn on an OffscreenCanvas 2D
//           context, which the engine rasterizes with aries-canvas.
//   layout: registerLayout(), LayoutChild, LayoutFragment, FragmentResult,
//           IntrinsicSizes, LayoutConstraints, LayoutEdges.
//           https://drafts.css-houdini.org/css-layout-api/
(function (bridge, global) {
  "use strict";

  const PREFIX = "aries-css-worklet:";
  const realmName = String(global.name || "");
  if (realmName.indexOf(PREFIX) !== 0) return;
  const parts = realmName.slice(PREFIX.length).split(":");
  const kind = parts[0];
  const doc = +parts[1];
  if ((kind !== "paint" && kind !== "layout") || !(doc > 0)) return;

  const call = bridge.call;
  // From here on `import()` is refused in this realm, except for the module
  // loads this file requests through `cw.allowImport`.
  call("cw.sealRealm", "{}");
  const JSONstringify = global.JSON.stringify;
  const JSONparse = global.JSON.parse;
  const MapCtor = global.Map;
  const SetCtor = global.Set;
  const PromiseCtor = global.Promise;
  const Uint8ArrayCtor = global.Uint8Array;
  const DOMExceptionCtor = global.DOMException;
  const ObjectCtor = global.Object;
  const setTimeoutRef = global.setTimeout.bind(global);
  const OffscreenCanvasCtor = global.OffscreenCanvas;
  const TOKEN = { illegal: true };
  const SymbolIterator = global.Symbol.iterator;
  const SymbolToStringTag = global.Symbol.toStringTag;

  function native(op, args, bytes) {
    return call(op, JSONstringify(ObjectCtor.assign({ doc }, args)), bytes);
  }
  function define(name, value) {
    ObjectCtor.defineProperty(global, name, { value, writable: true, configurable: true, enumerable: false });
  }
  function tag(ctor, name) {
    ObjectCtor.defineProperty(ctor.prototype, SymbolToStringTag, { value: name, configurable: true });
  }
  function dom(name, message) { return new DOMExceptionCtor(message, name); }
  function stringList(value, what) {
    if (value === undefined || value === null) return [];
    const out = [];
    for (const item of value) out.push(String(item));
    return out;
  }
  function finiteOrNull(value) {
    return typeof value === "number" && value === value && value !== Infinity && value !== -Infinity && value >= 0 ? value : null;
  }

  // The page-facing sandbox of a worklet: no network, timers or workers.
  const REMOVED = [
    "fetch", "XMLHttpRequest", "WebSocket", "EventSource", "Worker", "SharedWorker", "importScripts",
    "setInterval", "clearInterval", "clearTimeout", "requestAnimationFrame", "cancelAnimationFrame",
    "indexedDB", "caches", "WebTransport",
  ];
  function sandbox() {
    for (const name of REMOVED) {
      try { delete global[name]; } catch (e) { /* not configurable */ }
    }
    try { delete global.setTimeout; } catch (e) { /* not configurable */ }
  }

  // ---- Typed values ------------------------------------------------------------------------------
  if (typeof global.CSSStyleValue !== "function") {
    class CSSStyleValue {
      constructor() { throw new TypeError("Illegal constructor"); }
      toString() { return this._text; }
    }
    define("CSSStyleValue", CSSStyleValue);
  }
  const NativeStyleValue = global.CSSStyleValue;
  function makeValue(proto, fields) {
    const object = ObjectCtor.create(proto);
    for (const key of ObjectCtor.keys(fields)) {
      ObjectCtor.defineProperty(object, key, { value: fields[key], enumerable: key[0] !== "_", writable: key[0] === "_" });
    }
    return object;
  }
  const unitProto = ObjectCtor.create(NativeStyleValue.prototype, {
    toString: { value() { return this.unit === "number" ? String(this.value) : this.unit === "percent" ? this.value + "%" : this.value + this.unit; } },
    [SymbolToStringTag]: { value: "CSSUnitValue" },
  });
  const keywordProto = ObjectCtor.create(NativeStyleValue.prototype, {
    toString: { value() { return this.value; } },
    [SymbolToStringTag]: { value: "CSSKeywordValue" },
  });
  const unparsedProto = ObjectCtor.create(NativeStyleValue.prototype, {
    toString: { value() { return this._text; } },
    [SymbolToStringTag]: { value: "CSSUnparsedValue" },
  });
  const NUMBER = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)([a-zA-Z]+|%)?$/;
  function styleValue(text) {
    const trimmed = String(text).trim();
    const match = NUMBER.exec(trimmed);
    if (match) {
      const unit = match[2] === undefined ? "number" : match[2] === "%" ? "percent" : match[2];
      return makeValue(unitProto, { value: +match[1], unit });
    }
    if (/^-?[a-zA-Z][a-zA-Z0-9-]*$/.test(trimmed)) return makeValue(keywordProto, { value: trimmed });
    return makeValue(unparsedProto, { length: 1, 0: trimmed, _text: trimmed });
  }

  class StylePropertyMapReadOnlyImpl {
    constructor(token, pairs) {
      if (token !== TOKEN) throw new TypeError("Illegal constructor");
      const map = new MapCtor();
      for (const pair of pairs) {
        if (pair[1] !== "") map.set(pair[0], [styleValue(pair[1])]);
      }
      ObjectCtor.defineProperty(this, "_map", { value: map });
    }
    get(name) { const list = this._map.get(String(name)); return list === undefined ? undefined : list[0]; }
    getAll(name) { const list = this._map.get(String(name)); return list === undefined ? [] : list.slice(); }
    has(name) { return this._map.has(String(name)); }
    get size() { return this._map.size; }
    forEach(callback, thisArg) { for (const [key, value] of this._map) callback.call(thisArg, value, key, this); }
    keys() { return this._map.keys(); }
    values() { return this._map.values(); }
    entries() { return this._map.entries(); }
    [SymbolIterator]() { return this._map.entries(); }
  }
  tag(StylePropertyMapReadOnlyImpl, "StylePropertyMapReadOnly");
  if (typeof global.StylePropertyMapReadOnly !== "function") define("StylePropertyMapReadOnly", StylePropertyMapReadOnlyImpl);
  function styleMap(pairs) { return new StylePropertyMapReadOnlyImpl(TOKEN, pairs); }

  // The syntax string of a registered argument decides how its text is typed.
  function parseArgument(text, syntax) {
    const value = styleValue(text);
    const wanted = typeof syntax === "string" ? syntax.trim() : "*";
    if (/^<(length|number|percentage|integer|angle|time|resolution|length-percentage)>$/.test(wanted) && value.unit === undefined) {
      return makeValue(unparsedProto, { length: 1, 0: String(text), _text: String(text) });
    }
    return value;
  }

  // ---- Paint -----------------------------------------------------------------------------------------
  const paintRegistry = new MapCtor();
  const paintInstances = new MapCtor();
  let currentScale = 1;

  if (kind === "paint") {
    const GETTERS = [
      "fillStyle", "strokeStyle", "globalAlpha", "globalCompositeOperation", "imageSmoothingEnabled",
      "imageSmoothingQuality", "lineWidth", "lineCap", "lineJoin", "miterLimit", "lineDashOffset",
      "shadowOffsetX", "shadowOffsetY", "shadowBlur", "shadowColor",
    ];
    const METHODS = [
      "save", "restore", "scale", "rotate", "translate", "transform", "setTransform", "resetTransform",
      "getTransform", "createLinearGradient", "createRadialGradient", "createConicGradient", "createPattern",
      "clearRect", "fillRect", "strokeRect", "beginPath", "fill", "stroke", "clip", "isPointInPath",
      "isPointInStroke", "drawImage", "setLineDash", "getLineDash", "closePath", "moveTo", "lineTo",
      "quadraticCurveTo", "bezierCurveTo", "arcTo", "rect", "roundRect", "arc", "ellipse",
    ];
    // PaintRenderingContext2D is a restricted view of an OffscreenCanvas 2D
    // context: it has no text, pixel readback, filter or canvas element.
    // https://drafts.css-houdini.org/css-paint-api/#paintrenderingcontext2d
    const inner = new global.WeakMap();
    class PaintRenderingContext2D {
      constructor(token, context) {
        if (token !== TOKEN) throw new TypeError("Illegal constructor");
        inner.set(this, context);
      }
    }
    for (const name of GETTERS) {
      ObjectCtor.defineProperty(PaintRenderingContext2D.prototype, name, {
        enumerable: true, configurable: true,
        get() { return inner.get(this)[name]; },
        set(value) { inner.get(this)[name] = value; },
      });
    }
    for (const name of METHODS) {
      ObjectCtor.defineProperty(PaintRenderingContext2D.prototype, name, {
        enumerable: true, configurable: true, writable: true,
        value: { [name](...args) { return inner.get(this)[name](...args); } }[name],
      });
    }
    tag(PaintRenderingContext2D, "PaintRenderingContext2D");
    define("PaintRenderingContext2D", PaintRenderingContext2D);

    class PaintSize {
      constructor(token, width, height) {
        if (token !== TOKEN) throw new TypeError("Illegal constructor");
        ObjectCtor.defineProperty(this, "width", { value: width, enumerable: true });
        ObjectCtor.defineProperty(this, "height", { value: height, enumerable: true });
      }
    }
    tag(PaintSize, "PaintSize");
    define("PaintSize", PaintSize);
    ObjectCtor.defineProperty(global, "devicePixelRatio", { get() { return currentScale; }, configurable: true, enumerable: true });

    define("registerPaint", function registerPaint(name, paintCtor) {
      name = String(name);
      if (name === "") throw new TypeError("The paint name must not be empty.");
      if (typeof paintCtor !== "function") throw new TypeError("The paint class must be a constructor.");
      if (paintRegistry.has(name)) throw dom("InvalidModificationError", "A paint class with name '" + name + "' is already registered.");
      const proto = paintCtor.prototype;
      if (proto === null || typeof proto !== "object") throw new TypeError("The paint class has no prototype object.");
      if (typeof proto.paint !== "function") throw new TypeError("The paint class has no paint() method.");
      const inputProperties = stringList(paintCtor.inputProperties);
      const inputArguments = stringList(paintCtor.inputArguments);
      const options = paintCtor.contextOptions;
      const alpha = options === undefined || options === null ? true : options.alpha !== false;
      const reply = native("cw.registerPaint", { name, inputProperties, inputArguments, alpha });
      if (reply !== "true") throw dom("InvalidModificationError", "A paint class with name '" + name + "' is already registered.");
      paintRegistry.set(name, { ctor: paintCtor, inputArguments, alpha });
    });
  }

  function paintOne(task) {
    const entry = paintRegistry.get(task.name);
    const fail = function () { native("cw.paintDone", { id: task.id, key: task.key, width: 0, height: 0, ok: false }); };
    if (entry === undefined) { fail(); return; }
    const scale = task.scale > 0 ? task.scale : 1;
    const widthPx = Math.max(1, Math.round(task.width * scale));
    const heightPx = Math.max(1, Math.round(task.height * scale));
    try {
      let instance = paintInstances.get(task.name);
      if (instance === undefined) {
        instance = new entry.ctor();
        paintInstances.set(task.name, instance);
      }
      const canvas = new OffscreenCanvasCtor(widthPx, heightPx);
      const context = canvas.getContext("2d");
      if (!entry.alpha) {
        context.fillStyle = "#000";
        context.fillRect(0, 0, widthPx, heightPx);
      }
      // Author code draws in CSS pixels; the bitmap has device pixels.
      context.setTransform(scale, 0, 0, scale, 0, 0);
      currentScale = scale;
      const args = task.arguments.map(function (text, index) { return parseArgument(text, entry.inputArguments[index]); });
      instance.paint(new global.PaintRenderingContext2D(TOKEN, context), new global.PaintSize(TOKEN, task.width, task.height), styleMap(task.properties), args);
      const data = context.getImageData(0, 0, widthPx, heightPx).data;
      native("cw.paintDone", { id: task.id, key: task.key, width: widthPx, height: heightPx, ok: true },
        new Uint8ArrayCtor(data.buffer, data.byteOffset, data.byteLength));
    } catch (error) {
      fail();
    }
  }

  // ---- Layout ----------------------------------------------------------------------------------------
  const layoutRegistry = new MapCtor();
  let session = 0;

  function constraintsToWire(constraints) {
    const c = constraints === undefined || constraints === null ? {} : constraints;
    return {
      availableInlineSize: finiteOrNull(c.availableInlineSize),
      availableBlockSize: finiteOrNull(c.availableBlockSize),
      fixedInlineSize: finiteOrNull(c.fixedInlineSize),
      fixedBlockSize: finiteOrNull(c.fixedBlockSize),
      percentageInlineSize: finiteOrNull(c.percentageInlineSize),
      percentageBlockSize: finiteOrNull(c.percentageBlockSize),
    };
  }

  if (kind === "layout") {
    class IntrinsicSizes {
      constructor(token, min, max) {
        if (token !== TOKEN) throw new TypeError("Illegal constructor");
        ObjectCtor.defineProperty(this, "minContentSize", { value: min, enumerable: true });
        ObjectCtor.defineProperty(this, "maxContentSize", { value: max, enumerable: true });
      }
    }
    tag(IntrinsicSizes, "IntrinsicSizes");
    define("IntrinsicSizes", IntrinsicSizes);

    class LayoutConstraints {
      constructor(token, wire) {
        if (token !== TOKEN) throw new TypeError("Illegal constructor");
        const infinite = function (value) { return value === null ? Infinity : value; };
        const own = function (name, value) { ObjectCtor.defineProperty(this, name, { value, enumerable: true }); }.bind(this);
        own("availableInlineSize", infinite(wire.availableInlineSize));
        own("availableBlockSize", infinite(wire.availableBlockSize));
        own("fixedInlineSize", wire.fixedInlineSize);
        own("fixedBlockSize", wire.fixedBlockSize);
        own("percentageInlineSize", wire.percentageInlineSize === null ? undefined : wire.percentageInlineSize);
        own("percentageBlockSize", wire.percentageBlockSize === null ? undefined : wire.percentageBlockSize);
        own("blockFragmentationOffset", null);
        own("blockFragmentationType", "none");
        own("data", null);
      }
    }
    tag(LayoutConstraints, "LayoutConstraints");
    define("LayoutConstraints", LayoutConstraints);

    class LayoutEdges {
      constructor(token, border, padding, scrollbar) {
        if (token !== TOKEN) throw new TypeError("Illegal constructor");
        const sum = function (i) { return border[i] + padding[i] + scrollbar[i]; };
        const own = function (name, value) { ObjectCtor.defineProperty(this, name, { value, enumerable: true }); }.bind(this);
        own("inlineStart", sum(0));
        own("inlineEnd", sum(1));
        own("blockStart", sum(2));
        own("blockEnd", sum(3));
        own("inline", sum(0) + sum(1));
        own("block", sum(2) + sum(3));
      }
    }
    tag(LayoutEdges, "LayoutEdges");
    define("LayoutEdges", LayoutEdges);

    // A fragment a child produced. The offsets are what layout() assigns.
    class LayoutFragment {
      constructor(token, childIndex, wire) {
        if (token !== TOKEN) throw new TypeError("Illegal constructor");
        ObjectCtor.defineProperty(this, "_child", { value: childIndex });
        ObjectCtor.defineProperty(this, "inlineSize", { value: wire.inlineSize, enumerable: true });
        ObjectCtor.defineProperty(this, "blockSize", { value: wire.blockSize, enumerable: true });
        ObjectCtor.defineProperty(this, "data", { value: null, enumerable: true });
        ObjectCtor.defineProperty(this, "breakToken", { value: null, enumerable: true });
        ObjectCtor.defineProperty(this, "_baseline", { value: wire.baseline === undefined ? null : wire.baseline });
        this.inlineOffset = 0;
        this.blockOffset = 0;
      }
    }
    tag(LayoutFragment, "LayoutFragment");
    define("LayoutFragment", LayoutFragment);

    class FragmentResult {
      constructor(options) {
        const o = options === undefined || options === null ? {} : options;
        ObjectCtor.defineProperty(this, "inlineSize", { value: +o.inlineSize || 0, enumerable: true });
        ObjectCtor.defineProperty(this, "blockSize", { value: +o.blockSize || 0, enumerable: true });
        ObjectCtor.defineProperty(this, "childFragments", { value: o.childFragments === undefined ? [] : Array.from(o.childFragments), enumerable: true });
        ObjectCtor.defineProperty(this, "data", { value: o.data === undefined ? null : o.data, enumerable: true });
        ObjectCtor.defineProperty(this, "breakToken", { value: null, enumerable: true });
        ObjectCtor.defineProperty(this, "baseline", { value: o.baseline === undefined ? null : o.baseline, enumerable: true });
      }
    }
    tag(FragmentResult, "FragmentResult");
    define("FragmentResult", FragmentResult);

    class LayoutChild {
      constructor(token, sessionId, index, pairs) {
        if (token !== TOKEN) throw new TypeError("Illegal constructor");
        ObjectCtor.defineProperty(this, "_session", { value: sessionId });
        ObjectCtor.defineProperty(this, "_index", { value: index });
        ObjectCtor.defineProperty(this, "styleMap", { value: styleMap(pairs), enumerable: true });
      }
      intrinsicSizes() {
        const reply = call("cw.childCall", JSONstringify({ doc, session: this._session, child: this._index, what: { call: "intrinsicSizes" } }));
        const wire = typeof reply === "string" ? JSONparse(reply) : null;
        if (wire === null) return PromiseCtor.reject(dom("AbortError", "The layout was abandoned."));
        return PromiseCtor.resolve(new IntrinsicSizes(TOKEN, wire.minContentSize, wire.maxContentSize));
      }
      layoutNextFragment(constraints, breakToken) {
        const what = constraintsToWire(constraints);
        what.call = "layoutNextFragment";
        const reply = call("cw.childCall", JSONstringify({ doc, session: this._session, child: this._index, what }));
        const wire = typeof reply === "string" ? JSONparse(reply) : null;
        if (wire === null) return PromiseCtor.reject(dom("AbortError", "The layout was abandoned."));
        return PromiseCtor.resolve(new LayoutFragment(TOKEN, this._index, wire));
      }
    }
    tag(LayoutChild, "LayoutChild");
    define("LayoutChild", LayoutChild);

    define("registerLayout", function registerLayout(name, layoutCtor) {
      name = String(name);
      if (name === "") throw new TypeError("The layout name must not be empty.");
      if (typeof layoutCtor !== "function") throw new TypeError("The layout class must be a constructor.");
      if (layoutRegistry.has(name)) throw dom("InvalidModificationError", "A layout class with name '" + name + "' is already registered.");
      const proto = layoutCtor.prototype;
      if (proto === null || typeof proto !== "object") throw new TypeError("The layout class has no prototype object.");
      if (typeof proto.layout !== "function") throw new TypeError("The layout class has no layout() method.");
      const inputProperties = stringList(layoutCtor.inputProperties);
      const childInputProperties = stringList(layoutCtor.childInputProperties);
      const hasIntrinsicSizes = typeof proto.intrinsicSizes === "function";
      const reply = native("cw.registerLayout", { name, inputProperties, childInputProperties, hasIntrinsicSizes });
      if (reply !== "true") throw dom("InvalidModificationError", "A layout class with name '" + name + "' is already registered.");
      layoutRegistry.set(name, { ctor: layoutCtor });
    });
  }

  function layoutFinish(task, result) {
    native("cw.layoutDone", { session: task.session, result });
  }

  function layoutOne(task, intrinsic) {
    const entry = layoutRegistry.get(task.name);
    if (entry === undefined) { layoutFinish(task, null); return; }
    let children, edges, map, instance;
    try {
      children = task.childProperties.map(function (pairs, index) { return new global.LayoutChild(TOKEN, task.session, index, pairs); });
      edges = new global.LayoutEdges(TOKEN, task.border, task.padding, task.scrollbar);
      map = styleMap(task.properties);
      instance = new entry.ctor();
    } catch (error) { layoutFinish(task, null); return; }
    let promise;
    try {
      promise = intrinsic
        ? PromiseCtor.resolve(instance.intrinsicSizes(children, edges, map))
        : PromiseCtor.resolve(instance.layout(children, edges, new global.LayoutConstraints(TOKEN, task.constraints), map, null));
    } catch (error) { layoutFinish(task, null); return; }
    promise.then(function (result) {
      if (result === undefined || result === null || typeof result !== "object") { layoutFinish(task, null); return; }
      if (intrinsic) {
        layoutFinish(task, { minContentSize: +result.minContentSize || 0, maxContentSize: +result.maxContentSize || 0 });
        return;
      }
      const placements = [];
      const seen = new SetCtor();
      for (const fragment of result.childFragments || []) {
        if (fragment === null || typeof fragment !== "object" || typeof fragment._child !== "number" || seen.has(fragment._child)) continue;
        seen.add(fragment._child);
        placements.push({
          child: fragment._child,
          inlineOffset: +fragment.inlineOffset || 0,
          blockOffset: +fragment.blockOffset || 0,
          inlineSize: fragment.inlineSize,
          blockSize: fragment.blockSize,
        });
      }
      let baseline = null;
      if (typeof result.baseline === "number") baseline = result.baseline;
      layoutFinish(task, { inlineSize: +result.inlineSize || 0, blockSize: +result.blockSize || 0, baseline, children: placements });
    }, function () { layoutFinish(task, null); });
  }

  // ---- Module loading and the task loop ---------------------------------------------------------
  function loadModule(task) {
    // A dynamic import lets several modules share one global scope. The host
    // allows exactly this one specifier; the module's own `import()` is refused.
    call("cw.allowImport", JSONstringify({ url: task.url }));
    import(task.url).then(
      function () { native("cw.loaded", { req: task.req, ok: true, error: "" }); },
      function (error) { native("cw.loaded", { req: task.req, ok: false, error: String(error && error.message ? error.message : error) }); }
    );
  }

  let stopped = false;
  function tick() {
    if (stopped) return;
    try {
      const reply = call("cw.next", JSONstringify({ doc, kind, timeout: 20 }));
      if (typeof reply === "string") {
        const task = JSONparse(reply);
        switch (task.t) {
          case "module": loadModule(task); break;
          case "paint": paintOne(task); break;
          case "layout": layoutOne(task, false); break;
          case "intrinsic": layoutOne(task, true); break;
          case "shutdown": stopped = true; if (typeof global.close === "function") global.close(); return;
          default: break;
        }
      }
    } catch (error) {
      // The document was released; there is nothing left to serve.
      stopped = true;
      return;
    }
    setTimeoutRef(tick, 0);
  }
  sandbox();
  setTimeoutRef(tick, 0);
})
