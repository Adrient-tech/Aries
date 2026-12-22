// DevTools page agent. The bridge evaluates this once per document; it
// answers Chrome DevTools Protocol commands from inside the page and queues
// events for the bridge to poll. It reads the page; it changes it only when
// DevTools asks (editing attributes, removing nodes).
(() => {
  if (window.__ariesDT) return 'present';
  const nodes = new Map(), ids = new WeakMap(), known = new Set(), expanded = new Set();
  const objs = new Map();
  let nextNode = 1, nextObj = 1;
  const events = [];
  const emit = (method, params) => events.push({method, params});
  const bodies = new Map();
  let netId = 1, t0 = performance.timeOrigin;
  const nowSec = () => (performance.timeOrigin + performance.now()) / 1000;

  // ---- remote objects -------------------------------------------------
  const subtypeOf = v => Array.isArray(v) ? 'array' : v === null ? 'null' : v instanceof Node ? 'node' :
    v instanceof Error ? 'error' : v instanceof RegExp ? 'regexp' : v instanceof Date ? 'date' :
    v instanceof Map ? 'map' : v instanceof Set ? 'set' : v instanceof Promise ? 'promise' : undefined;
  const describe_ = v => {
    try {
      if (typeof v === 'function') return String(v).split('\n')[0].slice(0, 200);
      if (v instanceof Node) return v.nodeName.toLowerCase() + (v.id ? '#' + v.id : '');
      if (Array.isArray(v)) return 'Array(' + v.length + ')';
      if (v instanceof Error) return String(v.stack || v);
      if (typeof v === 'object') return (v.constructor && v.constructor.name) || 'Object';
      return String(v);
    } catch { return 'Object'; }
  };
  const preview = v => {
    const props = [];
    let overflow = false;
    try {
      const keys = Object.keys(v);
      overflow = keys.length > 5;
      for (const k of keys.slice(0, 5)) {
        let x = v[k], t = typeof x;
        props.push({name: k, type: t === 'object' && x === null ? 'object' : t,
          value: t === 'object' || t === 'function' ? describe_(x) : String(x).slice(0, 100)});
      }
    } catch {}
    return {type: Array.isArray(v) ? 'object' : 'object', subtype: subtypeOf(v), overflow, properties: props,
      description: describe_(v)};
  };
  const remote = (v, group) => {
    const t = typeof v;
    if (v === undefined) return {type: 'undefined'};
    if (v === null) return {type: 'object', subtype: 'null', value: null};
    if (t === 'number') return Number.isFinite(v) ? {type: t, value: v, description: String(v)} :
      {type: t, unserializableValue: String(v), description: String(v)};
    if (t === 'string' || t === 'boolean') return {type: t, value: v};
    if (t === 'bigint') return {type: t, unserializableValue: v + 'n', description: v + 'n'};
    if (t === 'symbol') return {type: t, description: String(v), objectId: keep(v, group)};
    const o = {type: t === 'function' ? 'function' : 'object', className: (v.constructor && v.constructor.name) || 'Object',
      description: describe_(v), objectId: keep(v, group)};
    const s = subtypeOf(v);
    if (s) o.subtype = s;
    if (t === 'object') o.preview = preview(v);
    return o;
  };
  const keep = (v, group) => { const id = 'o' + nextObj++; objs.set(id, {v, group}); return id; };
  const fromArg = a => a && a.objectId ? objs.get(a.objectId)?.v :
    a && 'unserializableValue' in a ? (0, eval)(a.unserializableValue.replace(/n$/, '') + (/n$/.test(a.unserializableValue) ? 'n' : '')) : a?.value;
  const exception = e => ({exceptionId: nextObj++, text: 'Uncaught', lineNumber: 0, columnNumber: 0,
    exception: remote(e), stackTrace: undefined});

  // ---- DOM ---------------------------------------------------------------
  const idOf = n => {
    let id = ids.get(n);
    if (!id) { id = nextNode++; ids.set(n, id); nodes.set(id, n); }
    return id;
  };
  const skip = n => n.nodeType === 8 && false || (n.nodeType === 3 && !/\S/.test(n.nodeValue) &&
    !(n.parentNode && /^(PRE|TEXTAREA)$/.test(n.parentNode.nodeName)));
  const kids = n => Array.from(n.childNodes).filter(c => !skip(c));
  const toNode = (n, depth) => {
    const id = idOf(n);
    known.add(id);
    const o = {nodeId: id, backendNodeId: id, nodeType: n.nodeType, nodeName: n.nodeName,
      localName: n.nodeType === 1 ? n.localName : '', nodeValue: n.nodeType === 1 ? '' : n.nodeValue || ''};
    if (n.parentNode) o.parentId = idOf(n.parentNode);
    if (n.nodeType === 1) {
      o.attributes = [];
      for (const a of n.attributes) o.attributes.push(a.name, a.value);
      o.frameId = 'main';
    }
    if (n.nodeType === 10) { o.publicId = n.publicId; o.systemId = n.systemId; }
    if (n.nodeType === 9) { o.documentURL = location.href; o.baseURL = document.baseURI; o.xmlVersion = ''; }
    const list = kids(n);
    if (n.nodeType === 1 || n.nodeType === 9 || n.nodeType === 11) {
      o.childNodeCount = list.length;
      if (depth !== 0) o.children = list.map(c => toNode(c, depth < 0 ? depth : depth - 1));
    }
    if (n.shadowRoot) o.shadowRoots = [toNode(n.shadowRoot, depth)];
    return o;
  };
  const node = id => { const n = nodes.get(id); if (!n) throw new Error('Could not find node with given id'); return n; };
  const path = n => { const s = []; for (; n && n.nodeType === 1; n = n.parentNode) {
    let i = 1; for (let p = n.previousElementSibling; p; p = p.previousElementSibling) if (p.localName === n.localName) i++;
    s.unshift(n.localName + '[' + i + ']'); } return '/' + s.join('/'); };

  let overlay = null;
  const highlight = (n, color) => {
    hideHighlight();
    if (!n || n.nodeType !== 1) return;
    const r = n.getBoundingClientRect();
    overlay = document.createElement('div');
    overlay.setAttribute('data-aries-devtools', '');
    overlay.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;border:1px solid #3b82f6;' +
      'background:rgba(59,130,246,.25);left:' + r.left + 'px;top:' + r.top + 'px;width:' + r.width + 'px;height:' + r.height + 'px';
    document.documentElement.appendChild(overlay);
  };
  const hideHighlight = () => { if (overlay) { overlay.remove(); overlay = null; } };

  new MutationObserver(list => {
    for (const m of list) {
      if (m.target === overlay || (m.addedNodes[0] && m.addedNodes[0] === overlay) || (m.removedNodes[0] && m.removedNodes[0].hasAttribute?.('data-aries-devtools'))) continue;
      const pid = ids.get(m.target);
      if (m.type === 'attributes') {
        if (pid && known.has(pid)) {
          if (m.target.hasAttribute(m.attributeName)) emit('DOM.attributeModified', {nodeId: pid, name: m.attributeName, value: m.target.getAttribute(m.attributeName)});
          else emit('DOM.attributeRemoved', {nodeId: pid, name: m.attributeName});
        }
      } else if (m.type === 'characterData') {
        if (pid && known.has(pid)) emit('DOM.characterDataModified', {nodeId: pid, characterData: m.target.data});
      } else if (pid && known.has(pid)) {
        for (const r of m.removedNodes) { const rid = ids.get(r); if (rid) emit('DOM.childNodeRemoved', {parentNodeId: pid, nodeId: rid}); }
        for (const a of m.addedNodes) {
          if (skip(a) || a === overlay) continue;
          const prev = a.previousSibling; let p = prev; while (p && skip(p)) p = p.previousSibling;
          emit('DOM.childNodeInserted', {parentNodeId: pid, previousNodeId: p ? idOf(p) : 0, node: toNode(a, 0)});
        }
        emit('DOM.childNodeCountUpdated', {nodeId: pid, childNodeCount: kids(m.target).length});
      }
    }
  }).observe(document, {subtree: true, childList: true, attributes: true, characterData: true});

  // ---- CSS -----------------------------------------------------------------
  const styleProps = decl => {
    const out = [];
    for (let i = 0; i < decl.length; i++) {
      const n = decl[i];
      out.push({name: n, value: decl.getPropertyValue(n), important: decl.getPropertyPriority(n) === 'important', implicit: false, text: n + ': ' + decl.getPropertyValue(n) + ';', parsedOk: true, disabled: false});
    }
    return out;
  };
  const matched = el => {
    const rules = [];
    for (const sheet of document.styleSheets) {
      let list; try { list = sheet.cssRules; } catch { continue; }
      const walk = rs => { for (const r of rs) {
        if (r.type === 1) { let ok = false; try { ok = el.matches(r.selectorText); } catch {}
          if (ok) rules.push({rule: {selectorList: {selectors: r.selectorText.split(',').map(t => ({text: t.trim()})), text: r.selectorText},
            origin: 'regular', style: {cssProperties: styleProps(r.style), shorthandEntries: [], cssText: r.style.cssText},
            styleSheetId: 'sheet' + Array.prototype.indexOf.call(document.styleSheets, sheet)}, matchingSelectors: [0]}); }
        else if (r.cssRules && (r.type === 4 || r.type === 12)) walk(r.cssRules); } };
      walk(list);
    }
    return rules;
  };

  // ---- console and network capture ----------------------------------------
  const argText = a => { try { return typeof a === 'string' ? a : remote(a); } catch { return String(a); } };
  for (const level of ['log', 'debug', 'info', 'error', 'warn', 'dir', 'table', 'trace']) {
    const orig = console[level];
    console[level] = function (...args) {
      emit('Runtime.consoleAPICalled', {type: level === 'warn' ? 'warning' : level, args: args.map(a => remote(a, 'console')),
        executionContextId: 1, timestamp: Date.now(), stackTrace: {callFrames: []}});
      return orig.apply(this, args);
    };
  }
  addEventListener('error', e => emit('Runtime.exceptionThrown', {timestamp: Date.now(), exceptionDetails: {exceptionId: nextObj++,
    text: 'Uncaught', lineNumber: (e.lineno || 1) - 1, columnNumber: (e.colno || 1) - 1, url: e.filename,
    exception: e.error ? remote(e.error) : {type: 'string', value: e.message}}}));
  addEventListener('unhandledrejection', e => emit('Runtime.exceptionThrown', {timestamp: Date.now(), exceptionDetails: {exceptionId: nextObj++,
    text: 'Uncaught (in promise)', lineNumber: 0, columnNumber: 0, exception: remote(e.reason)}}));

  const hdrs = h => { const o = {}; try { h.forEach((v, k) => { o[k] = v; }); } catch {} return o; };
  const resType = u => /\.(png|jpe?g|gif|webp|svg|ico)(\?|$)/i.test(u) ? 'Image' : /\.css(\?|$)/i.test(u) ? 'Stylesheet' :
    /\.m?js(\?|$)/i.test(u) ? 'Script' : /\.(woff2?|ttf|otf)(\?|$)/i.test(u) ? 'Font' : 'Fetch';
  const origFetch = window.fetch;
  window.fetch = async function (input, init) {
    const url = new Request(input, init).url, id = 'n' + netId++, method = (init && init.method) || (input && input.method) || 'GET';
    emit('Network.requestWillBeSent', {requestId: id, loaderId: 'l1', documentURL: location.href, timestamp: nowSec(), wallTime: Date.now() / 1000,
      type: 'Fetch', initiator: {type: 'script'}, request: {url, method, headers: hdrs(new Headers((init && init.headers) || {})), initialPriority: 'Medium', referrerPolicy: 'strict-origin-when-cross-origin'}});
    try {
      const res = await origFetch.apply(this, arguments);
      emit('Network.responseReceived', {requestId: id, loaderId: 'l1', timestamp: nowSec(), type: 'Fetch',
        response: {url, status: res.status, statusText: res.statusText, headers: hdrs(res.headers), mimeType: (res.headers.get('content-type') || '').split(';')[0], connectionReused: false, connectionId: 0, encodedDataLength: 0, securityState: 'unknown'}});
      res.clone().text().then(t => { bodies.set(id, t.slice(0, 2e6)); emit('Network.loadingFinished', {requestId: id, timestamp: nowSec(), encodedDataLength: t.length}); }, () => {});
      return res;
    } catch (e) {
      emit('Network.loadingFailed', {requestId: id, timestamp: nowSec(), type: 'Fetch', errorText: String(e.message || e)});
      throw e;
    }
  };
  const xOpen = XMLHttpRequest.prototype.open, xSend = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.open = function (method, url) { this.__dt = {method, url: new URL(url, location.href).href}; return xOpen.apply(this, arguments); };
  XMLHttpRequest.prototype.send = function () {
    const d = this.__dt; if (d) {
      const id = 'n' + netId++;
      emit('Network.requestWillBeSent', {requestId: id, loaderId: 'l1', documentURL: location.href, timestamp: nowSec(), wallTime: Date.now() / 1000, type: 'XHR', initiator: {type: 'script'}, request: {url: d.url, method: d.method, headers: {}, initialPriority: 'Medium', referrerPolicy: 'strict-origin-when-cross-origin'}});
      this.addEventListener('load', () => {
        emit('Network.responseReceived', {requestId: id, loaderId: 'l1', timestamp: nowSec(), type: 'XHR', response: {url: d.url, status: this.status, statusText: this.statusText, headers: {}, mimeType: (this.getResponseHeader('content-type') || '').split(';')[0], connectionReused: false, connectionId: 0, encodedDataLength: 0, securityState: 'unknown'}});
        try { if (typeof this.response === 'string') bodies.set(id, this.response.slice(0, 2e6)); } catch {}
        emit('Network.loadingFinished', {requestId: id, timestamp: nowSec(), encodedDataLength: 0});
      });
      this.addEventListener('error', () => emit('Network.loadingFailed', {requestId: id, timestamp: nowSec(), type: 'XHR', errorText: 'net::ERR_FAILED'}));
    }
    return xSend.apply(this, arguments);
  };
  const seenRes = new Set();
  const sweepResources = () => {
    for (const e of performance.getEntriesByType('resource')) {
      if (e.initiatorType === 'fetch' || e.initiatorType === 'xmlhttprequest' || seenRes.has(e.name + e.startTime)) continue;
      seenRes.add(e.name + e.startTime);
      const id = 'n' + netId++, type = resType(e.name), ts = (performance.timeOrigin + e.startTime) / 1000;
      emit('Network.requestWillBeSent', {requestId: id, loaderId: 'l1', documentURL: location.href, timestamp: ts, wallTime: ts, type, initiator: {type: 'parser'}, request: {url: e.name, method: 'GET', headers: {}, initialPriority: 'Medium', referrerPolicy: 'strict-origin-when-cross-origin'}});
      emit('Network.responseReceived', {requestId: id, loaderId: 'l1', timestamp: ts + e.duration / 1000, type, response: {url: e.name, status: 200, statusText: 'OK', headers: {}, mimeType: '', connectionReused: false, connectionId: 0, encodedDataLength: e.transferSize || 0, securityState: 'unknown'}});
      emit('Network.loadingFinished', {requestId: id, timestamp: ts + e.duration / 1000, encodedDataLength: e.transferSize || 0});
    }
  };

  // Scripts, breakpoints and call frames belong to V8's inspector (see session.rs).

  // ---- timeline observers (Tracing) ------------------------------------------------
  // Paint timing, layout shifts, long tasks, event timing and user timing, stamped
  // with performance.now(); the bridge puts them on the engine's clock.
  let trace = null;
  const traceStart = () => {
    if (trace) return {};
    trace = {events: [], observers: [], unsupported: [], lcp: 0, cls: 0};
    const watch = (type, handler, extra) => {
      try {
        const handle = list => { for (const e of list.getEntries()) handler(e); };
        const o = new PerformanceObserver(handle);
        o.observe(Object.assign({type, buffered: true}, extra || {}));
        trace.observers.push({o, handler});
      } catch { trace.unsupported.push(type); }
    };
    const add = e => trace && trace.events.push(e);
    watch('paint', e => add({name: e.name === 'first-paint' ? 'firstPaint' : 'firstContentfulPaint', cat: 'loading,rail,devtools.timeline', ph: 'R', ts: e.startTime, args: {frame: 'main'}}));
    watch('largest-contentful-paint', e => add({name: 'largestContentfulPaint::Candidate', cat: 'loading,rail,devtools.timeline', ph: 'R', ts: e.startTime, args: {frame: 'main', data: {size: e.size, type: e.element ? e.element.localName : '', candidateIndex: ++trace.lcp}}}));
    watch('layout-shift', e => { trace.cls += e.value; add({name: 'LayoutShift', cat: 'loading', ph: 'I', s: 't', ts: e.startTime, args: {frame: 'main', data: {score: e.value, cumulative_score: trace.cls, had_recent_input: !!e.hadRecentInput, is_main_frame: true}}}); });
    watch('longtask', e => add({name: 'RunTask', cat: 'disabled-by-default-devtools.timeline', ph: 'X', ts: e.startTime, dur: e.duration, args: {}}));
    watch('event', e => add({name: 'EventDispatch', cat: 'devtools.timeline', ph: 'X', ts: e.startTime, dur: e.duration, args: {data: {type: e.name}}}), {durationThreshold: 16});
    watch('measure', e => add({name: e.name, cat: 'blink.user_timing', ph: 'X', ts: e.startTime, dur: e.duration, args: {}}));
    watch('mark', e => add({name: e.name, cat: 'blink.user_timing', ph: 'R', ts: e.startTime, args: {}}));
    return {};
  };
  const traceStop = () => {
    const t = trace;
    if (!t) return {events: [], unsupported: [], now: performance.now(), timeOrigin: performance.timeOrigin};
    for (const {o, handler} of t.observers) { try { for (const e of o.takeRecords()) handler(e); o.disconnect(); } catch {} }
    trace = null;
    return {events: t.events, unsupported: t.unsupported, now: performance.now(), timeOrigin: performance.timeOrigin};
  };

  // ---- DOM breakpoints ---------------------------------------------------------------------
  // Pause after the change (a mutation observer callback runs once the script that
  // changed the DOM has returned) in a script of its own that is not blackboxed.
  const domBreaks = new Map();
  let domObserver = null;
  const hasBreak = (n, type) => { const t = n && ids.get(n); return !!(t && domBreaks.get(t) && domBreaks.get(t).has(type)); };
  const ensureDomObserver = () => {
    if (domObserver) return;
    domObserver = new MutationObserver(list => {
      let hit = false;
      for (const m of list) {
        if (m.target === overlay) continue;
        if (m.type === 'attributes' && hasBreak(m.target, 'attribute-modified')) hit = true;
        if (m.type === 'childList' || m.type === 'characterData') {
          for (let n = m.target; n && !hit; n = n.parentNode) if (hasBreak(n, 'subtree-modified')) hit = true;
          for (const r of m.removedNodes) if (hasBreak(r, 'node-removed')) hit = true;
        }
      }
      if (hit && window.__ariesDT.domBreak) window.__ariesDT.domBreak();
    });
    domObserver.observe(document, {subtree: true, childList: true, attributes: true, characterData: true});
  };

  // ---- user agent emulation ----------------------------------------------------------------
  // The page sees the emulated user agent and platform. (Request headers keep the engine's own.)
  const setUserAgent = p => {
    for (const [key, value] of [['userAgent', p.userAgent], ['platform', p.platform]]) {
      try {
        if (value) Object.defineProperty(Navigator.prototype, key, {configurable: true, enumerable: true, get: () => value});
        else delete Navigator.prototype[key];
      } catch {}
    }
    return {};
  };

  // ---- command table --------------------------------------------------------
  const noop = () => ({});
  const evalIn = async (expr, p) => {
    try {
      let v = (0, eval)(expr);
      if (p.awaitPromise) v = await v;
      return {result: remote(v, p.objectGroup)};
    } catch (e) { return {result: remote(e, p.objectGroup), exceptionDetails: exception(e)}; }
  };
  const props = (v, own) => {
    const out = [];
    const seen = new Set();
    for (let o = v; o != null && out.length < 500; o = own ? null : Object.getPrototypeOf(o)) {
      for (const k of Reflect.ownKeys(Object(o))) {
        if (seen.has(k)) continue; seen.add(k);
        let d = Object.getOwnPropertyDescriptor(Object(o), k);
        const e = {name: String(k), configurable: d.configurable, enumerable: d.enumerable, isOwn: o === v};
        if ('value' in d) { e.value = remote(d.value); e.writable = d.writable; }
        else { if (d.get) e.get = remote(d.get); if (d.set) e.set = remote(d.set); }
        out.push(e);
      }
      if (o === Object.prototype) break;
    }
    return out;
  };
  const C = {
    'Runtime.enable': () => { emit('Runtime.executionContextCreated', {context: {id: 1, origin: location.origin, name: '', uniqueId: 'ctx1', auxData: {isDefault: true, type: 'default', frameId: 'main'}}}); return {}; },
    'Runtime.evaluate': p => evalIn(p.expression, p),
    'Runtime.callFunctionOn': async p => {
      try {
        const self = p.objectId ? objs.get(p.objectId)?.v : undefined;
        const f = (0, eval)('(' + p.functionDeclaration + ')');
        let v = f.apply(self, (p.arguments || []).map(fromArg));
        if (p.awaitPromise) v = await v;
        return {result: p.returnByValue ? {type: typeof v, value: v} : remote(v, p.objectGroup)};
      } catch (e) { return {result: remote(e), exceptionDetails: exception(e)}; }
    },
    'Runtime.getProperties': p => {
      const v = objs.get(p.objectId)?.v;
      return {result: v == null ? [] : props(v, p.ownProperties), internalProperties: []};
    },
    'Runtime.releaseObject': p => { objs.delete(p.objectId); return {}; },
    'Runtime.releaseObjectGroup': p => { for (const [k, o] of objs) if (o.group === p.objectGroup) objs.delete(k); return {}; },
    'Runtime.awaitPromise': async p => { try { return {result: remote(await objs.get(p.promiseObjectId).v)}; } catch (e) { return {result: remote(e), exceptionDetails: exception(e)}; } },
    'Runtime.globalLexicalScopeNames': () => ({names: []}),
    'Runtime.compileScript': () => ({}),
    'Runtime.getIsolateId': () => ({id: 'aries'}),
    'DOM.getDocument': p => {
      const root = toNode(document, p.depth === undefined ? 1 : p.depth);
      // "Inspect" from the page menu leaves the clicked element here.
      const pick = window.__ariesPick;
      if (pick) { window.__ariesPick = null; setTimeout(() => emit('DOM.inspectNodeRequested', {backendNodeId: idOf(pick)}), 300); }
      return {root};
    },
    'DOM.requestChildNodes': p => { const n = node(p.nodeId); expanded.add(p.nodeId); emit('DOM.setChildNodes', {parentId: p.nodeId, nodes: kids(n).map(c => toNode(c, p.depth === undefined ? 1 : p.depth))}); return {}; },
    'DOM.querySelector': p => { const r = node(p.nodeId).querySelector(p.selector); return {nodeId: r ? idOf(r) : 0}; },
    'DOM.querySelectorAll': p => ({nodeIds: Array.from(node(p.nodeId).querySelectorAll(p.selector)).map(idOf)}),
    'DOM.getOuterHTML': p => { const n = node(p.nodeId); return {outerHTML: n.outerHTML !== undefined ? n.outerHTML : n.documentElement ? n.documentElement.outerHTML : n.nodeValue}; },
    'DOM.setOuterHTML': p => { node(p.nodeId).outerHTML = p.outerHTML; return {}; },
    'DOM.setAttributeValue': p => { node(p.nodeId).setAttribute(p.name, p.value); return {}; },
    'DOM.setAttributesAsText': p => { const n = node(p.nodeId), t = document.createElement('div'); t.innerHTML = '<i ' + p.text + '></i>';
      for (const a of t.firstChild.attributes) n.setAttribute(a.name, a.value); if (p.name && !t.firstChild.hasAttribute(p.name)) n.removeAttribute(p.name); return {}; },
    'DOM.removeAttribute': p => { node(p.nodeId).removeAttribute(p.name); return {}; },
    'DOM.removeNode': p => { node(p.nodeId).remove(); return {}; },
    'DOM.setNodeValue': p => { node(p.nodeId).nodeValue = p.value; return {}; },
    'DOM.getAttributes': p => { const o = []; for (const a of node(p.nodeId).attributes) o.push(a.name, a.value); return {attributes: o}; },
    'DOM.describeNode': p => { const n = p.nodeId ? node(p.nodeId) : objs.get(p.objectId)?.v; return {node: toNode(n, p.depth || 0)}; },
    'DOM.resolveNode': p => ({object: remote(node(p.nodeId || p.backendNodeId), p.objectGroup)}),
    'DOM.requestNode': p => { const n = objs.get(p.objectId)?.v; return {nodeId: idOf(n)}; },
    'DOM.pushNodesByBackendIdsToFrontend': p => {
      // Send the children of every ancestor the frontend has not expanded yet.
      for (const id of p.backendNodeIds) {
        const n = nodes.get(id); if (!n) continue;
        const chain = []; for (let a = n.parentNode; a; a = a.parentNode) chain.unshift(a);
        for (const a of chain) { const aid = idOf(a); if (!expanded.has(aid)) { expanded.add(aid);
          emit('DOM.setChildNodes', {parentId: aid, nodes: kids(a).map(c => toNode(c, 0))}); } }
      }
      return {nodeIds: p.backendNodeIds};
    },
    'DOM.pushNodeByPathToFrontend': () => ({nodeId: 0}),
    'DOM.getBoxModel': p => { const r = node(p.nodeId || p.backendNodeId).getBoundingClientRect(), q = [r.left, r.top, r.right, r.top, r.right, r.bottom, r.left, r.bottom];
      return {model: {content: q, padding: q, border: q, margin: q, width: Math.round(r.width), height: Math.round(r.height)}}; },
    'DOM.getNodeForLocation': p => { const e = document.elementFromPoint(p.x, p.y); return e ? {backendNodeId: idOf(e), frameId: 'main', nodeId: idOf(e)} : {backendNodeId: 0, frameId: 'main'}; },
    'DOM.getSearchResults': () => ({nodeIds: []}),
    'DOM.performSearch': p => { let r = []; try { r = Array.from(document.querySelectorAll(p.query)); } catch {} const id = 's' + nextObj++; objs.set(id, {v: r}); return {searchId: id, resultCount: r.length}; },
    'DOM.discardSearchResults': noop,
    'DOM.markUndoableState': noop,
    'DOM.focus': p => { node(p.nodeId).focus?.(); return {}; },
    'DOM.scrollIntoViewIfNeeded': p => { node(p.nodeId).scrollIntoView?.({block: 'nearest'}); return {}; },
    'DOM.getFrameOwner': () => ({backendNodeId: 0}),
    'DOM.copyTo': noop, 'DOM.moveTo': noop,
    'Overlay.highlightNode': p => { highlight(nodes.get(p.nodeId || p.backendNodeId)); return {}; },
    'Overlay.hideHighlight': () => { hideHighlight(); return {}; },
    'CSS.getComputedStyleForNode': p => { const cs = getComputedStyle(node(p.nodeId)), out = []; for (let i = 0; i < cs.length; i++) out.push({name: cs[i], value: cs.getPropertyValue(cs[i])}); return {computedStyle: out}; },
    'CSS.getInlineStylesForNode': p => { const n = node(p.nodeId); return n.style ? {inlineStyle: {cssProperties: styleProps(n.style), shorthandEntries: [], cssText: n.style.cssText}} : {}; },
    'CSS.getMatchedStylesForNode': p => { const n = node(p.nodeId); return {matchedCSSRules: matched(n), inlineStyle: n.style ? {cssProperties: styleProps(n.style), shorthandEntries: [], cssText: n.style.cssText} : undefined, inherited: [], pseudoElements: [], inheritedPseudoElements: [], cssKeyframesRules: []}; },
    'CSS.getPlatformFontsForNode': () => ({fonts: []}),
    'CSS.getStyleSheetText': p => { const i = +String(p.styleSheetId).replace('sheet', ''), sh = document.styleSheets[i]; let t = ''; try { for (const r of sh.cssRules) t += r.cssText + '\n'; } catch {} return {text: t}; },
    'CSS.getBackgroundColors': () => ({}),
    'CSS.setEffectivePropertyValueForNode': p => { node(p.nodeId).style.setProperty(p.propertyName, p.value); return {}; },
    'Page.enable': () => { emit('Page.frameNavigated', {frame: {id: 'main', loaderId: 'l1', url: location.href, domainAndRegistry: location.hostname, securityOrigin: location.origin, mimeType: 'text/html', secureContextType: 'Secure', crossOriginIsolatedContextType: 'NotIsolated', gatedAPIFeatures: []}, type: 'Navigation'}); return {}; },
    'Page.getFrameTree': () => ({frameTree: {frame: {id: 'main', loaderId: 'l1', url: location.href, securityOrigin: location.origin, mimeType: 'text/html', secureContextType: 'Secure', crossOriginIsolatedContextType: 'NotIsolated', gatedAPIFeatures: []}}}),
    'Page.getResourceTree': () => { const res = [], seen = new Set();
      for (const e of performance.getEntriesByType('resource')) { if (seen.has(e.name)) continue; seen.add(e.name); res.push({url: e.name, type: resType(e.name) === 'Fetch' ? 'Other' : resType(e.name), mimeType: '', contentSize: e.decodedBodySize || 0}); }
      return {frameTree: {frame: {id: 'main', loaderId: 'l1', url: location.href, securityOrigin: location.origin, mimeType: 'text/html', secureContextType: 'Secure', crossOriginIsolatedContextType: 'NotIsolated', gatedAPIFeatures: []}, resources: res}}; },
    'Page.getResourceContent': async p => { if (p.url === location.href) return {content: document.documentElement.outerHTML, base64Encoded: false};
      const r = await origFetch(p.url); return {content: await r.text(), base64Encoded: false}; },
    'Page.getNavigationHistory': () => ({currentIndex: 0, entries: [{id: 1, url: location.href, userTypedURL: location.href, title: document.title, transitionType: 'typed'}]}),
    'Page.getLayoutMetrics': () => ({cssVisualViewport: {pageX: scrollX, pageY: scrollY, clientWidth: innerWidth, clientHeight: innerHeight, scale: 1}, cssContentSize: {x: 0, y: 0, width: document.documentElement.scrollWidth, height: document.documentElement.scrollHeight}}),
    'Page.getOriginTrials': () => ({originTrials: []}),
    'Page.addScriptToEvaluateOnNewDocument': () => ({identifier: '1'}),
    'Page.getAppManifest': () => ({url: '', errors: []}),
    // Source maps and other files the frontend wants through the page (same origin rules as the page).
    'Aries.fetchText': async p => {
      const r = await origFetch(p.url, {credentials: p.includeCredentials ? 'include' : 'same-origin', cache: p.disableCache ? 'reload' : 'default'});
      const text = await r.text();
      return {status: r.status, ok: r.ok, text: text.slice(0, 20000000), headers: hdrs(r.headers)};
    },
    'Aries.traceStart': () => traceStart(),
    'Aries.traceStop': () => traceStop(),
    'Emulation.setUserAgentOverride': p => setUserAgent(p),
    'DOMDebugger.setDOMBreakpoint': p => {
      const n = node(p.nodeId);
      if (!['subtree-modified', 'attribute-modified', 'node-removed'].includes(p.type)) throw new Error('Unknown DOM breakpoint type: ' + p.type);
      if (!domBreaks.has(p.nodeId)) domBreaks.set(p.nodeId, new Set());
      domBreaks.get(p.nodeId).add(p.type);
      ensureDomObserver();
      return {};
    },
    'DOMDebugger.removeDOMBreakpoint': p => {
      const set = domBreaks.get(p.nodeId);
      if (set) { set.delete(p.type); if (!set.size) domBreaks.delete(p.nodeId); }
      return {};
    },
    'Performance.enable': noop,
    'Performance.getMetrics': () => ({metrics: [{name: 'Timestamp', value: nowSec()}, {name: 'Nodes', value: document.getElementsByTagName('*').length}, {name: 'JSHeapUsedSize', value: performance.memory ? performance.memory.usedJSHeapSize : 0}, {name: 'JSHeapTotalSize', value: performance.memory ? performance.memory.totalJSHeapSize : 0}]}),
    'Network.getResponseBody': p => { if (!bodies.has(p.requestId)) throw new Error('No resource with given identifier found'); return {body: bodies.get(p.requestId), base64Encoded: false}; },
    'DOMStorage.getDOMStorageItems': p => { const s = p.storageId.isLocalStorage ? localStorage : sessionStorage; const o = []; for (let i = 0; i < s.length; i++) o.push([s.key(i), s.getItem(s.key(i))]); return {entries: o}; },
    'DOMStorage.setDOMStorageItem': p => { (p.storageId.isLocalStorage ? localStorage : sessionStorage).setItem(p.key, p.value); return {}; },
    'DOMStorage.removeDOMStorageItem': p => { (p.storageId.isLocalStorage ? localStorage : sessionStorage).removeItem(p.key); return {}; },
    'DOMStorage.clear': p => { (p.storageId.isLocalStorage ? localStorage : sessionStorage).clear(); return {}; },
    'Storage.getCookies': () => ({cookies: document.cookie ? document.cookie.split('; ').map(c => { const i = c.indexOf('='); return {name: c.slice(0, i), value: c.slice(i + 1), domain: location.hostname, path: '/', expires: -1, size: c.length, httpOnly: false, secure: location.protocol === 'https:', session: true, priority: 'Medium', sameParty: false, sourceScheme: 'Unset', sourcePort: +location.port || 443}; }) : []}),
  };
  const NOOP = ['DOM.enable', 'DOM.disable', 'CSS.enable', 'CSS.disable', 'Network.enable', 'Network.disable', 'Network.setCacheDisabled', 'Network.setBypassServiceWorker', 'Network.clearBrowserCache', 'Network.clearBrowserCookies', 'Network.setAttachDebugFrontendHeader', 'Log.enable', 'Log.disable', 'Log.clear',
    'Page.disable', 'Page.setLifecycleEventsEnabled', 'Page.bringToFront', 'Page.setAdBlockingEnabled', 'Page.stopLoading', 'Runtime.discardConsoleEntries',
    'Overlay.enable', 'Overlay.disable', 'Overlay.setShowViewportSizeOnResize', 'Overlay.setInspectMode', 'Overlay.setShowGridOverlays', 'Overlay.setShowFlexOverlays', 'Overlay.setShowScrollSnapOverlays', 'Overlay.setShowContainerQueryOverlays', 'Overlay.setShowIsolatedElements', 'Overlay.setShowHinge',
    'Inspector.enable', 'Performance.disable',
    'DOMStorage.enable', 'DOMStorage.disable', 'Storage.trackIndexedDBForOrigin', 'Storage.trackCacheStorageForOrigin', 'Storage.setInterestGroupTracking', 'Target.setAutoAttach', 'Target.setDiscoverTargets', 'ServiceWorker.enable', 'Security.enable', 'Audits.enable', 'Memory.getDOMCounters', 'BackgroundService.startObserving', 'Fetch.disable', 'WebAuthn.disable', 'Media.enable', 'Animation.enable', 'CacheStorage.requestCacheNames', 'IndexedDB.enable', 'Autofill.enable', 'Preload.enable', 'Browser.setDownloadBehavior'];
  for (const m of NOOP) C[m] = C[m] || noop;
  C['Browser.getVersion'] = () => ({protocolVersion: '1.3', product: 'Aries', revision: '0', userAgent: navigator.userAgent, jsVersion: 'V8'});
  C['Target.getTargetInfo'] = () => ({targetInfo: {targetId: 'page', type: 'page', title: document.title, url: location.href, attached: true, canAccessOpener: false}});

  window.__ariesDT = {
    async call(method, params) {
      const f = C[method];
      if (!f) return {error: {code: -32601, message: "'" + method + "' wasn't found"}};
      try { const r = await f(params || {}); sweepResources(); return {result: r === undefined ? {} : r}; }
      catch (e) { return {error: {code: -32000, message: String(e && e.message || e)}}; }
    },
    drain() { sweepResources(); return events.splice(0, events.length); },
    // For the bridge: the node id of a node that V8's inspector handed out, and the object behind an agent object id.
    nodeId(n) { return n instanceof Node ? idOf(n) : 0; },
    objectFor(id) { const o = objs.get(id); return o ? o.v : undefined; },
  };
  return 'installed';
})()
