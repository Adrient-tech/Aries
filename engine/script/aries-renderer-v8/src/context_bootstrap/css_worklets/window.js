// CSS.paintWorklet and CSS.layoutWorklet for Aries (Window realm). Evaluated
// once per window as a function (bridge, global). `bridge.document` is the
// worklet document id of this window and `bridge.call(op, json)` runs a native
// operation. Each worklet owns one dedicated worker (its own thread and
// isolate) that runs scope.js; `addModule()` queues a module load there and the
// promise settles when the worker reports it.
// https://drafts.css-houdini.org/css-worklets/
(function (bridge, global) {
  "use strict";

  const call = bridge.call;
  const doc = bridge.document;
  const JSONstringify = global.JSON.stringify;
  const JSONparse = global.JSON.parse;
  const PromiseCtor = global.Promise;
  const MapCtor = global.Map;
  const SetCtor = global.Set;
  const ObjectCtor = global.Object;
  const DOMExceptionCtor = global.DOMException;
  const setTimeoutRef = global.setTimeout.bind(global);
  const SymbolToStringTag = global.Symbol.toStringTag;

  function native(op, args) {
    return call(op, JSONstringify(ObjectCtor.assign({ doc }, args)));
  }
  function dom(name, message) { return new DOMExceptionCtor(message, name); }

  const pending = new MapCtor(); // request id -> { resolve, reject, worklet }
  let nextRequest = 1;
  let pumping = false;

  function schedule() {
    if (pumping || pending.size === 0) return;
    pumping = true;
    setTimeoutRef(pump, 8);
  }

  // Finished paint images and late registrations arrive from worklet
  // threads. The page waker turns them into a page task (no timer). Only a
  // page without a waker falls back to this watch, which slows down while
  // nothing changes.
  let watching = false, quiet = 0;
  function watchInvalidations() {
    if (watching) return;
    watching = true;
    let woken = false;
    try { woken = native("cw.watch", {}) === "true"; } catch (error) { woken = false; }
    if (!woken) setTimeoutRef(checkInvalidations, 16);
  }
  function checkInvalidations() {
    let changed = false;
    try { changed = native("cw.invalidate", {}) === "true"; } catch (error) { watching = false; return; }
    quiet = changed ? 0 : quiet + 1;
    setTimeoutRef(checkInvalidations, quiet > 120 ? 250 : 16);
  }

  function pump() {
    pumping = false;
    let results;
    try {
      results = JSONparse(native("cw.poll", {}));
    } catch (error) {
      for (const [id, load] of pending) { pending.delete(id); load.reject(dom("AbortError", "The worklet is gone.")); }
      return;
    }
    for (const entry of results) {
      const load = pending.get(entry[0]);
      if (load === undefined) continue;
      pending.delete(entry[0]);
      if (entry[1]) {
        load.worklet.loaded.add(load.url);
        watchInvalidations();
        load.resolve(undefined);
      } else {
        load.reject(dom("AbortError", entry[2] || "The worklet module failed to load."));
      }
    }
    schedule();
  }

  const workletBase = global.Worklet && global.Worklet.prototype ? global.Worklet.prototype : ObjectCtor.prototype;

  function createWorklet(kind) {
    const state = { worker: null, loaded: new SetCtor() };

    function startWorker() {
      if (state.worker !== null) return true;
      // The realm is a dedicated worker; its name tells scope.js which
      // worklet and document it serves.
      const blob = new global.Blob(["/* Aries CSS worklet realm */"], { type: "text/javascript" });
      const url = global.URL.createObjectURL(blob);
      try {
        state.worker = new global.Worker(url, { name: "aries-css-worklet:" + kind + ":" + doc });
      } catch (error) {
        global.URL.revokeObjectURL(url);
        return false;
      }
      state.worker.onerror = function (event) {
        for (const [id, load] of pending) {
          if (load.worklet !== state) continue;
          pending.delete(id);
          load.reject(dom("AbortError", "The worklet failed to start."));
        }
        state.worker = null;
        if (event && event.preventDefault) event.preventDefault();
      };
      return true;
    }

    // `Worklet.addModule(moduleURL, options)`. A module added before resolves
    // at once and is not evaluated again.
    function addModule(moduleURL, options) {
      let href;
      try {
        href = new global.URL(String(moduleURL), (global.document && global.document.baseURI) || global.location.href).href;
      } catch (error) {
        return PromiseCtor.reject(dom("SyntaxError", "The module URL is invalid."));
      }
      if (options !== undefined && options !== null && typeof options !== "object") {
        return PromiseCtor.reject(new TypeError("The options argument is not an object."));
      }
      if (state.loaded.has(href)) return PromiseCtor.resolve(undefined);
      if (!startWorker()) return PromiseCtor.reject(dom("NotSupportedError", "Worklets are not available."));
      const request = nextRequest++;
      return new PromiseCtor(function (resolve, reject) {
        pending.set(request, { resolve, reject, worklet: state, url: href });
        let accepted;
        try {
          accepted = native("cw.module", { kind, req: request, url: href });
        } catch (error) {
          pending.delete(request);
          reject(error);
          return;
        }
        if (accepted !== "true") {
          pending.delete(request);
          reject(dom("AbortError", "The worklet document is closed."));
          return;
        }
        schedule();
      });
    }

    const proto = ObjectCtor.create(workletBase);
    ObjectCtor.defineProperty(proto, "addModule", {
      value: addModule, writable: true, configurable: true, enumerable: true,
    });
    ObjectCtor.defineProperty(proto, SymbolToStringTag, { value: "Worklet", configurable: true });
    const worklet = ObjectCtor.create(proto);
    return { worklet, state };
  }

  const paint = createWorklet("paint");
  const layout = createWorklet("layout");

  const css = global.CSS;
  if (css !== undefined && css !== null) {
    ObjectCtor.defineProperty(css, "paintWorklet", { get() { return paint.worklet; }, enumerable: true, configurable: true });
    ObjectCtor.defineProperty(css, "layoutWorklet", { get() { return layout.worklet; }, enumerable: true, configurable: true });
  }

  // Release the worklet threads and cached images with the page.
  global.addEventListener("pagehide", function (event) {
    if (event && event.persisted) return;
    try { native("cw.close", {}); } catch (error) { /* already closed */ }
    for (const worklet of [paint, layout]) {
      if (worklet.state.worker !== null) {
        try { worklet.state.worker.terminate(); } catch (error) { /* gone */ }
        worklet.state.worker = null;
      }
    }
  });
})
