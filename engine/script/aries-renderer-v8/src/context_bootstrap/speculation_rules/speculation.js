(function (native, global) {
  'use strict';
  // Speculation Rules: <script type="speculationrules"> prefetch and prerender rules.
  //
  // What happens for a matching URL
  //   prefetch  : one low-priority GET through the page's own fetch(), so cookies,
  //               CSP connect-src, the HTTP cache and DevTools all apply. Same-origin
  //               URLs use the page's credentials; cross-origin URLs are fetched
  //               anonymously (no cookies, no referrer). The HTTP cache and the warm
  //               connection make the later navigation faster.
  //   prerender : the browser loads the URL in a hidden second page of the same tab
  //               (document.prerendering is true there) and swaps it in when the user
  //               follows a link to it (prerenderingchange fires). Same-origin only.
  //               The request goes to the browser through the private host bridge
  //               below. A host without prerender support never takes the queue;
  //               then, after 3 s, the prefetch plus a bounded warm-up of the
  //               document's scripts, stylesheets and images is used instead.
  //
  // Host bridge: the browser tab calls globalThis[Symbol.for('aries.speculation')]
  // .take(readyUrls) after input and every 2 s. It returns { prerender: [urls],
  // activate: url | null }. The browser checks every URL again (same origin,
  // limits), so a page that calls the bridge itself gains nothing it could not
  // already do with a rule set.
  //
  // In a prerendered page, APIs that need the user (popups, dialogs, permission
  // prompts, fullscreen, vibration) wait until activation, as the specification asks.
  //
  // Safe limits (constants below): 50 eager and 2 lazy prefetches, 10 eager and 2 lazy
  // prerenders, 4 MiB per document, 32 MiB per page, 24 subresources of at most 8 MiB.
  // Nothing starts while the tab is hidden, offline or in data-saver mode; everything
  // in flight is aborted when the page is hidden or unloaded.
  const doc = global.document;
  if (!doc || typeof global.fetch !== 'function') return;
  const { Promise, Object, Map, Set, URL, Array, JSON, Math } = global;
  const setTimeoutRef = global.setTimeout.bind(global);
  const clearTimeoutRef = global.clearTimeout.bind(global);

  const LIMITS = {
    eagerPrefetch: 50, lazyPrefetch: 2, eagerPrerender: 10, lazyPrerender: 2,
    documentBytes: 4 * 1024 * 1024, totalBytes: 32 * 1024 * 1024,
    subresources: 24, subresourceBytes: 8 * 1024 * 1024, subresourceConcurrency: 4,
    rulesetBytes: 1024 * 1024, rulesPerSet: 256, urlsPerRule: 1000, links: 5000,
    fetchTimeoutMs: 15000, hoverMs: 200, eagerDelayMs: 10, rescanDelayMs: 50,
  };
  const EAGERNESS = ['immediate', 'eager', 'moderate', 'conservative'];
  const REFERRER = ['', 'no-referrer', 'no-referrer-when-downgrade', 'same-origin', 'origin',
    'strict-origin', 'origin-when-cross-origin', 'strict-origin-when-cross-origin', 'unsafe-url'];
  const REQUIRES = ['anonymous-client-ip-when-cross-origin'];
  const ACTIONS = ['prefetch', 'prerender'];

  const warn = (message) => {
    try { global.console.warn('Speculation rules: ' + message); } catch (error) { /* no console */ }
  };

  // ------------------------------------------------------------ script.supports
  const Script = global.HTMLScriptElement;
  if (Script) {
    const original = typeof Script.supports === 'function' ? Script.supports : null;
    Object.defineProperty(Script, 'supports', {
      value: function supports(type) {
        if (arguments.length < 1) throw new TypeError("Failed to execute 'supports' on 'HTMLScriptElement': 1 argument required, but only 0 present.");
        if (String(type).toLowerCase() === 'speculationrules') return true;
        return original ? original.call(this, type) : ['classic', 'module', 'importmap'].includes(String(type));
      },
      writable: true, configurable: true, enumerable: true,
    });
  }

  // ------------------------------------------------------------ parsing
  const isObject = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
  const asArray = (value) => (Array.isArray(value) ? value : [value]);

  function compileHref(pattern, base) {
    if (typeof global.URLPattern !== 'function') return null;
    try {
      if (typeof pattern === 'string') return new global.URLPattern(pattern, base);
      if (isObject(pattern)) return new global.URLPattern(Object.assign({ baseURL: base }, pattern));
    } catch (error) { /* invalid pattern */ }
    return null;
  }

  // Returns a predicate (url, element) -> boolean, or null when the condition is invalid.
  function compileWhere(condition, base) {
    if (!isObject(condition)) return null;
    if ('and' in condition || 'or' in condition) {
      const key = 'and' in condition ? 'and' : 'or';
      if (!Array.isArray(condition[key])) return null;
      const parts = condition[key].map((part) => compileWhere(part, base));
      if (parts.some((part) => part === null)) return null;
      return key === 'and'
        ? (url, element) => parts.every((part) => part(url, element))
        : (url, element) => parts.some((part) => part(url, element));
    }
    if ('not' in condition) {
      const inner = compileWhere(condition.not, base);
      return inner && ((url, element) => !inner(url, element));
    }
    if ('href_matches' in condition) {
      const relative = condition.relative_to === 'ruleset' ? base : doc.baseURI;
      const patterns = asArray(condition.href_matches).map((pattern) => compileHref(pattern, relative));
      if (patterns.some((pattern) => pattern === null)) return null;
      return (url) => patterns.some((pattern) => { try { return pattern.test(url.href); } catch (error) { return false; } });
    }
    if ('selector_matches' in condition) {
      const selectors = asArray(condition.selector_matches);
      if (selectors.some((selector) => typeof selector !== 'string')) return null;
      try { for (const selector of selectors) doc.createDocumentFragment().querySelector(selector); } catch (error) { return null; }
      return (url, element) => !!element && selectors.some((selector) => { try { return element.matches(selector); } catch (error) { return false; } });
    }
    return null;
  }

  function parseRule(raw, action, base) {
    if (!isObject(raw)) return null;
    const requires = raw.requires === undefined ? [] : raw.requires;
    if (!Array.isArray(requires) || requires.some((item) => !REQUIRES.includes(item))) return null;
    const source = raw.source !== undefined ? raw.source : ('urls' in raw ? 'list' : ('where' in raw ? 'document' : 'list'));
    if (source !== 'list' && source !== 'document') return null;
    const eagerness = raw.eagerness === undefined ? (source === 'list' ? 'immediate' : 'conservative') : raw.eagerness;
    if (!EAGERNESS.includes(eagerness)) return null;
    const referrer = raw.referrer_policy === undefined ? '' : raw.referrer_policy;
    if (!REFERRER.includes(referrer)) return null;
    const rule = { action, eagerness, referrerPolicy: referrer, requiresAnonymousIp: requires.length > 0, source, urls: [], where: null, tag: typeof raw.tag === 'string' ? raw.tag : '' };
    if (source === 'list') {
      if ('where' in raw || !Array.isArray(raw.urls) || raw.urls.length > LIMITS.urlsPerRule) return null;
      const relativeTo = raw.relative_to === 'document' ? doc.baseURI : base;
      for (const item of raw.urls) {
        if (typeof item !== 'string') return null;
        try { rule.urls.push(new URL(item, relativeTo)); } catch (error) { /* skip an unparsable URL */ }
      }
      return rule;
    }
    if ('urls' in raw || 'relative_to' in raw) return null;
    rule.where = 'where' in raw ? compileWhere(raw.where, base) : (() => true);
    if (!rule.where) return null;
    return rule;
  }

  // Parses one <script type=speculationrules>. Returns { rules } or { error }.
  function parseRuleset(text, base) {
    if (text.length > LIMITS.rulesetBytes) return { error: 'the rule set is too large' };
    let json;
    try { json = JSON.parse(text); } catch (error) { return { error: 'the rule set is not valid JSON' }; }
    if (!isObject(json)) return { error: 'the rule set must be a JSON object' };
    const rules = [];
    for (const action of ACTIONS) {
      if (!(action in json)) continue;
      if (!Array.isArray(json[action])) return { error: `"${action}" must be an array` };
      for (const raw of json[action].slice(0, LIMITS.rulesPerSet)) {
        const rule = parseRule(raw, action, base);
        if (rule) rules.push(rule); else warn(`a ${action} rule was ignored because it is invalid or needs an unsupported feature`);
      }
    }
    return { rules };
  }

  // ------------------------------------------------------------ eligibility and limits
  const pageOrigin = () => doc.location.origin;
  const withoutHash = (url) => { const copy = new URL(url.href); copy.hash = ''; return copy.href; };

  function eligible(url, rule) {
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return false;
    if (url.username || url.password) return false;
    if (withoutHash(url) === withoutHash(new URL(doc.location.href))) return false;
    const sameOrigin = url.origin === pageOrigin();
    // Prerender only for same-origin documents; a cross-origin rule that needs an anonymous
    // client IP cannot be met without a proxy, so it is never started.
    if (rule.action === 'prerender' && !sameOrigin) return false;
    if (rule.requiresAnonymousIp && !sameOrigin) return false;
    return true;
  }

  function environmentAllows() {
    if (doc.visibilityState === 'hidden') return false;
    const connection = global.navigator && global.navigator.connection;
    if (connection && connection.saveData) return false;
    if (global.navigator && global.navigator.onLine === false) return false;
    return true;
  }

  const entries = new Map();           // "action url" -> entry
  let totalBytes = 0;
  const bucket = (entry) => (entry.eagerness === 'immediate' || entry.eagerness === 'eager' ? 'eager' : 'lazy');
  const capacity = (action, kind) => LIMITS[kind + (action === 'prefetch' ? 'Prefetch' : 'Prerender')];
  function count(action, kind) {
    let n = 0;
    for (const entry of entries.values()) if (entry.action === action && bucket(entry) === kind && !entry.cancelled) n++;
    return n;
  }

  function cancel(entry) {
    if (entry.cancelled) return;
    entry.cancelled = true;
    try { entry.controller.abort(); } catch (error) { /* already finished */ }
    entries.delete(entry.key);
  }

  // Makes room for one more entry. Lazy entries evict the oldest lazy entry; eager entries wait.
  function admit(action, kind) {
    const limit = capacity(action, kind);
    if (count(action, kind) < limit) return true;
    if (kind === 'lazy') {
      for (const entry of entries.values()) {
        if (entry.action === action && bucket(entry) === 'lazy') { cancel(entry); return true; }
      }
    }
    return false;
  }

  // ------------------------------------------------------------ network
  async function readBounded(response, limit) {
    const reader = response.body && response.body.getReader ? response.body.getReader() : null;
    if (!reader) return { text: '', bytes: 0, truncated: false };
    const decoder = new global.TextDecoder();
    let text = '', bytes = 0, truncated = false;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      bytes += value.length;
      if (bytes > limit) { truncated = true; try { await reader.cancel(); } catch (error) { /* ignore */ } break; }
      text += decoder.decode(value, { stream: true });
    }
    return { text, bytes, truncated };
  }

  function request(url, entry, extra) {
    const sameOrigin = url.origin === pageOrigin();
    const init = Object.assign({
      method: 'GET',
      credentials: sameOrigin ? 'include' : 'omit',
      mode: sameOrigin ? 'same-origin' : 'no-cors',
      redirect: 'follow',
      cache: 'default',
      priority: 'low',
      headers: { Purpose: 'prefetch' },
      signal: entry.controller.signal,
    }, extra);
    if (entry.referrerPolicy) init.referrerPolicy = entry.referrerPolicy;
    else if (!sameOrigin) init.referrerPolicy = 'no-referrer';
    return global.fetch(url.href, init);
  }

  async function warmSubresources(entry, html, base) {
    let parsed;
    try { parsed = new global.DOMParser().parseFromString(html, 'text/html'); } catch (error) { return; }
    const wanted = [];
    const add = (value) => {
      if (!value) return;
      try {
        const target = new URL(value, base);
        if (target.origin === pageOrigin() && !wanted.includes(target.href)) wanted.push(target.href);
      } catch (error) { /* ignore */ }
    };
    for (const link of parsed.querySelectorAll('link[rel~="stylesheet"][href], link[rel~="modulepreload"][href], link[rel~="preload"][href]')) add(link.getAttribute('href'));
    for (const script of parsed.querySelectorAll('script[src]')) add(script.getAttribute('src'));
    for (const image of [...parsed.querySelectorAll('img[src]')].slice(0, 6)) add(image.getAttribute('src'));
    let budget = LIMITS.subresourceBytes;
    const queue = wanted.slice(0, LIMITS.subresources);
    const worker = async () => {
      while (queue.length && !entry.cancelled && budget > 0) {
        const target = new URL(queue.shift());
        try {
          const response = await request(target, entry, { cache: 'force-cache', headers: { Purpose: 'prefetch' } });
          const { bytes } = await readBounded(response, Math.min(budget, LIMITS.subresourceBytes));
          budget -= bytes;
        } catch (error) { /* a failed subresource is not an error for the rule */ }
      }
    };
    await Promise.all(Array.from({ length: LIMITS.subresourceConcurrency }, worker));
  }

  async function execute(entry) {
    if (entry.action === 'prerender') {
      // The browser loads the page itself; fall back to fetching only when it does not answer.
      const waited = Date.now();
      while (!host.taken && !entry.cancelled && Date.now() - waited < HOST_WAIT_MS) {
        await new Promise((resolve) => setTimeoutRef(resolve, 100));
      }
      if (host.taken || entry.cancelled) { entry.state = 'done'; return; }
    }
    const timer = setTimeoutRef(() => cancel(entry), LIMITS.fetchTimeoutMs);
    try {
      const response = await request(entry.url, entry, { headers: { Purpose: 'prefetch', Accept: 'text/html,application/xhtml+xml;q=0.9,*/*;q=0.8' } });
      if (response.type === 'opaque') { entry.state = 'done'; return; }
      const kind = (response.headers.get('content-type') || '').toLowerCase();
      if (!response.ok || !kind.includes('html')) { entry.state = 'failed'; try { await response.body.cancel(); } catch (error) { /* ignore */ } return; }
      const room = Math.min(LIMITS.documentBytes, LIMITS.totalBytes - totalBytes);
      const { text, bytes, truncated } = await readBounded(response, room);
      totalBytes += bytes;
      entry.state = truncated ? 'failed' : 'done';
      if (!truncated && entry.action === 'prerender' && !entry.cancelled) await warmSubresources(entry, text, response.url || entry.url.href);
    } catch (error) {
      entry.state = 'failed';
    } finally {
      clearTimeoutRef(timer);
    }
  }

  function start(url, rule) {
    const key = `${rule.action} ${withoutHash(url)}`;
    if (entries.has(key) || !environmentAllows() || !eligible(url, rule)) return;
    // A prerender also covers a prefetch of the same URL.
    if (rule.action === 'prefetch' && entries.has(`prerender ${withoutHash(url)}`)) return;
    if (totalBytes >= LIMITS.totalBytes) return;
    const kind = rule.eagerness === 'immediate' || rule.eagerness === 'eager' ? 'eager' : 'lazy';
    if (!admit(rule.action, kind)) return;
    const entry = {
      key, url: new URL(withoutHash(url)), action: rule.action, eagerness: rule.eagerness, referrerPolicy: rule.referrerPolicy,
      requiresAnonymousIp: rule.requiresAnonymousIp, controller: new global.AbortController(), state: 'started', cancelled: false,
      owner: rule.owner,
    };
    entries.set(key, entry);
    if (rule.action === 'prerender') requestHostPrerender(entry.url);
    execute(entry);
  }

  // ------------------------------------------------------------ host bridge
  const host = { prerender: [], activate: null, taken: false, ready: new Set() };
  const HOST_WAIT_MS = 3000;
  Object.defineProperty(global, Symbol.for('aries.speculation'), {
    value: Object.freeze({
      take(ready) {
        host.taken = true;
        host.ready = new Set(Array.isArray(ready) ? ready.map(String) : []);
        const reply = { prerender: host.prerender.splice(0), activate: host.activate };
        host.activate = null;
        return reply;
      },
    }),
    enumerable: false, configurable: false, writable: false,
  });
  function requestHostPrerender(url) {
    const href = withoutHash(url);
    if (!host.prerender.includes(href) && host.prerender.length < LIMITS.eagerPrerender) host.prerender.push(href);
  }
  // A followed link to a ready prerender is handed to the browser, which swaps the page in.
  global.addEventListener('click', (event) => {
    if (event.defaultPrevented || event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    const link = closestLink(event.target);
    if (!link || link.hasAttribute('download')) return;
    const target = (link.getAttribute('target') || '_self').toLowerCase();
    if (target !== '_self' && target !== '_top') return;
    const url = anchorUrl(link);
    if (!url || !host.ready.has(withoutHash(url))) return;
    event.preventDefault();
    host.activate = url.href;
  });

  // ------------------------------------------------------------ prerendered page
  if (doc.prerendering) {
    const waiting = [];
    doc.addEventListener('prerenderingchange', () => { for (const run of waiting.splice(0)) { try { run(); } catch (error) { warn(String(error)); } } }, { once: true });
    const later = (fn) => new Promise((resolve, reject) => waiting.push(() => { try { resolve(fn()); } catch (error) { reject(error); } }));
    const defer = (object, name, immediate) => {
      if (!object || typeof object[name] !== 'function') return;
      const original = object[name];
      Object.defineProperty(object, name, {
        value: function () {
          if (!doc.prerendering) return original.apply(this, arguments);
          const self = this, args = arguments;
          if (immediate) { waiting.push(() => original.apply(self, args)); return immediate.value; }
          return later(() => original.apply(self, args));
        }, writable: true, configurable: true,
      });
    };
    defer(global, 'open', { value: null });
    defer(global, 'alert', { value: undefined });
    defer(global, 'confirm', { value: false });
    defer(global, 'prompt', { value: null });
    defer(global, 'print', { value: undefined });
    defer(global.Notification, 'requestPermission');
    defer(global.Element && global.Element.prototype, 'requestFullscreen');
    defer(global.Element && global.Element.prototype, 'requestPointerLock');
    defer(global.navigator, 'vibrate', { value: false });
    defer(global.navigator && global.navigator.geolocation, 'getCurrentPosition', { value: undefined });
    defer(global.navigator && global.navigator.mediaDevices, 'getUserMedia');
    defer(global.navigator && global.navigator.mediaDevices, 'getDisplayMedia');
    defer(global.navigator && global.navigator.clipboard, 'readText');
  }

  // ------------------------------------------------------------ rule sets
  const rulesets = new Map();   // script element -> { rules }
  let rescanTimer = 0;

  function readRuleset(element) {
    if (element.hasAttribute('src')) { warn('external speculation rule sets are not supported'); return null; }
    const result = parseRuleset(element.textContent || '', element.baseURI || doc.baseURI);
    if (result.error) {
      warn(result.error);
      try { element.dispatchEvent(new global.Event('error')); } catch (error) { /* ignore */ }
      return null;
    }
    for (const rule of result.rules) rule.owner = element;
    return result;
  }

  function rescan() {
    rescanTimer = 0;
    const present = new Set(doc.querySelectorAll('script[type="speculationrules"]'));
    for (const element of [...rulesets.keys()]) {
      if (!present.has(element)) { rulesets.delete(element); for (const entry of [...entries.values()]) if (entry.owner === element) cancel(entry); }
    }
    for (const element of present) {
      const text = element.textContent || '';
      const known = rulesets.get(element);
      if (known && known.text === text) continue;
      if (known) for (const entry of [...entries.values()]) if (entry.owner === element) cancel(entry);
      const parsed = readRuleset(element);
      if (parsed) rulesets.set(element, { rules: parsed.rules, text }); else rulesets.delete(element);
    }
    apply();
  }

  const anchors = () => [...doc.querySelectorAll('a[href], area[href]')].slice(0, LIMITS.links);
  function anchorUrl(element) { try { return new URL(element.href, doc.baseURI); } catch (error) { return null; } }
  function linkAllowed(element, rule) {
    const target = (element.getAttribute('target') || '_self').toLowerCase();
    const rel = (element.getAttribute('rel') || '').toLowerCase().split(/\s+/);
    if (rule.action === 'prerender' && rel.includes('nofollow')) return false;
    if (target !== '_self' && target !== '_top' && target !== '_parent') return false;
    return true;
  }

  // Starts every rule that is ready for its eagerness, now.
  function apply() {
    for (const { rules } of rulesets.values()) {
      for (const rule of rules) {
        if (rule.eagerness === 'moderate' || rule.eagerness === 'conservative') continue; // wait for user signals
        const launch = () => {
          if (rule.source === 'list') { for (const url of rule.urls) start(url, rule); return; }
          for (const element of anchors()) {
            const url = anchorUrl(element);
            if (url && linkAllowed(element, rule) && rule.where(url, element)) start(url, rule);
          }
        };
        if (rule.eagerness === 'eager') setTimeoutRef(launch, LIMITS.eagerDelayMs); else launch();
      }
    }
  }

  // Moderate: the pointer rested on a link for 200 ms or pressed it. Conservative: pressed.
  function signal(element, pressed) {
    const url = anchorUrl(element);
    if (!url) return;
    for (const { rules } of rulesets.values()) {
      for (const rule of rules) {
        const wantsPress = rule.eagerness === 'conservative';
        const wantsHover = rule.eagerness === 'moderate';
        if (!(wantsPress || wantsHover) || (wantsPress && !pressed)) continue;
        if (!linkAllowed(element, rule)) continue;
        if (rule.source === 'list') { if (rule.urls.some((candidate) => withoutHash(candidate) === withoutHash(url))) start(url, rule); }
        else if (rule.where(url, element)) start(url, rule);
      }
    }
  }
  const closestLink = (node) => (node && typeof node.closest === 'function' ? node.closest('a[href], area[href]') : null);
  let hoverTimer = 0, hoverTarget = null;
  doc.addEventListener('pointerover', (event) => {
    if (event.pointerType === 'touch') return;
    const link = closestLink(event.target);
    if (!link || link === hoverTarget) return;
    clearTimeoutRef(hoverTimer);
    hoverTarget = link;
    hoverTimer = setTimeoutRef(() => signal(link, false), LIMITS.hoverMs);
  }, true);
  doc.addEventListener('pointerout', (event) => {
    if (closestLink(event.target) === hoverTarget) { clearTimeoutRef(hoverTimer); hoverTarget = null; }
  }, true);
  const press = (event) => { const link = closestLink(event.target); if (link) signal(link, true); };
  doc.addEventListener('pointerdown', press, true);
  doc.addEventListener('touchstart', press, { capture: true, passive: true });

  // ------------------------------------------------------------ lifecycle
  function scheduleRescan() {
    if (!rescanTimer) rescanTimer = setTimeoutRef(rescan, LIMITS.rescanDelayMs);
  }
  if (typeof global.MutationObserver === 'function') {
    new global.MutationObserver(scheduleRescan).observe(doc, { childList: true, subtree: true, characterData: true });
  }
  const abortAll = () => { for (const entry of [...entries.values()]) cancel(entry); };
  doc.addEventListener('visibilitychange', () => { if (doc.visibilityState === 'hidden') abortAll(); else scheduleRescan(); });
  global.addEventListener('pagehide', abortAll);
  if (doc.readyState === 'loading') doc.addEventListener('DOMContentLoaded', scheduleRescan, { once: true });
  scheduleRescan();
})
