// chrome.* / browser.* for Aries extensions. The host fills in the
// __PLACEHOLDERS__ before the script runs. Each call goes to the loopback
// extension host (host.rs) as one POST; events come back by long polling.
(function () {
  'use strict';
  const BASE = "__BASE__", EXT = "__EXT__", KIND = "__KIND__", TAB = __TAB__;
  const MANIFEST = __MANIFEST__, MESSAGES = __MESSAGES__;
  // Taken now so later page scripts cannot swap them.
  const doFetch = globalThis.fetch.bind(globalThis);
  const toJson = JSON.stringify.bind(JSON);
  const wait = ms => new Promise(r => setTimeout(r, ms));
  let ctxId = null;

  const ser = v => {
    if (typeof v === 'function') return {__fn: String(v)};
    if (Array.isArray(v)) return v.map(ser);
    if (v && typeof v === 'object' && Object.getPrototypeOf(v) === Object.prototype) {
      const o = {};
      for (const k of Object.keys(v)) { if (v[k] !== undefined) o[k] = ser(v[k]); }
      return o;
    }
    return v === undefined ? null : v;
  };

  async function post(method, args) {
    const r = await doFetch(BASE + '/api', {
      method: 'POST', headers: {'Content-Type': 'text/plain'},
      body: toJson({ext: EXT, kind: KIND, ctx: ctxId, tab: TAB, url: String(location.href), method, args: args.map(ser)}),
    });
    const j = await r.json();
    if (!j.ok) throw new Error(j.error);
    return j.value;
  }
  let ready = null;

  const chrome = {};
  const call = (method, args) => {
    const last = args[args.length - 1];
    const cb = typeof last === 'function' ? last : null;
    const real = cb ? args.slice(0, -1) : args;
    const p = ready.then(() => post(method, real));
    if (!cb) return p;
    p.then(v => { chrome.runtime.lastError = undefined; cb(v); },
           e => { chrome.runtime.lastError = {message: e.message}; try { cb(); } finally { chrome.runtime.lastError = undefined; } });
    return undefined;
  };
  const fn = method => (...args) => call(method, args);

  class Ev {
    constructor() { this.l = new Set(); }
    addListener(f) { this.l.add(f); }
    removeListener(f) { this.l.delete(f); }
    hasListener(f) { return this.l.has(f); }
    fire(...a) { for (const f of [...this.l]) { try { f(...a); } catch (e) { console.error(e); } } }
  }

  const onMessage = new Ev();
  const dispatchMessage = ev => {
    let responded = false, keep = false;
    const respond = v => {
      if (responded) return;
      responded = true;
      post('runtime.reply', [{msgId: ev.msgId, value: v === undefined ? null : v, none: false}]).catch(() => {});
    };
    for (const f of [...onMessage.l]) {
      try {
        const r = f(ev.message, ev.sender, respond);
        if (r === true) keep = true;
        else if (r && typeof r.then === 'function') { keep = true; r.then(respond, () => respond(undefined)); }
      } catch (e) { console.error(e); }
    }
    if (!keep && !responded) post('runtime.reply', [{msgId: ev.msgId, none: true}]).catch(() => {});
  };

  const storageAreas = {};
  const storageChanged = new Ev();
  for (const area of ['local', 'sync', 'session', 'managed']) {
    const changed = new Ev();
    storageAreas[area] = {
      get: fn('storage.' + area + '.get'), set: fn('storage.' + area + '.set'),
      remove: fn('storage.' + area + '.remove'), clear: fn('storage.' + area + '.clear'),
      getBytesInUse: fn('storage.' + area + '.getBytesInUse'),
      onChanged: changed,
    };
  }
  const handle = e => {
    switch (e.t) {
      case 'message': dispatchMessage(e); break;
      case 'storage':
        storageAreas[e.area]?.onChanged.fire(e.changes);
        storageChanged.fire(e.changes, e.area);
        break;
      case 'installed': chrome.runtime.onInstalled.fire({reason: e.reason}); break;
      case 'startup': chrome.runtime.onStartup.fire(); break;
      case 'action': chrome.action.onClicked.fire(e.tab); chrome.browserAction.onClicked.fire(e.tab); break;
    }
  };
  async function pollLoop() {
    for (;;) {
      try {
        const r = await doFetch(BASE + '/poll?ctx=' + encodeURIComponent(ctxId));
        const evs = await r.json();
        if (evs === null) { ctxId = await post('ctx.register', []); continue; }
        for (const e of evs) handle(e);
      } catch (e) { await wait(1500); }
    }
  }

  // Lower-cased names: Chrome looks messages up case-insensitively.
  const messages = {};
  for (const k of Object.keys(MESSAGES)) messages[k.toLowerCase()] = MESSAGES[k];
  const getMessage = (name, subs) => {
    if (name === '@@extension_id') return EXT;
    if (name === '@@ui_locale') return 'en';
    const entry = messages[String(name).toLowerCase()];
    if (!entry || typeof entry.message !== 'string') return '';
    const list = subs === undefined ? [] : Array.isArray(subs) ? subs : [subs];
    const fill = text => text.replace(/\$(\d)/g, (m, d) => list[d - 1] ?? '');
    let out = entry.message.replace(/\$([A-Za-z0-9_@]+)\$/g, (m, p) => {
      const ph = entry.placeholders && entry.placeholders[p.toLowerCase()];
      return ph && typeof ph.content === 'string' ? fill(ph.content) : m;
    });
    out = fill(out);
    return out.replace(/\$\$/g, '$');
  };

  const alarms = new Map();
  const alarmOnAlarm = new Ev();
  const alarmApi = {
    create(name, info, cb) {
      if (typeof name === 'object') { cb = info; info = name; name = ''; }
      alarmApi.clear(name);
      const delay = info.when ? Math.max(0, info.when - Date.now()) : (info.delayInMinutes ?? info.periodInMinutes ?? 0) * 60000;
      const period = info.periodInMinutes ? info.periodInMinutes * 60000 : 0;
      const entry = {name, scheduledTime: Date.now() + delay, periodInMinutes: info.periodInMinutes};
      const fire = () => {
        alarmOnAlarm.fire({name, scheduledTime: entry.scheduledTime, periodInMinutes: entry.periodInMinutes});
        if (period) { entry.scheduledTime = Date.now() + period; entry.timer = setTimeout(fire, period); }
        else alarms.delete(name);
      };
      entry.timer = setTimeout(fire, delay);
      alarms.set(name, entry);
      if (typeof cb === 'function') cb();
      return Promise.resolve();
    },
    get(name, cb) { const a = alarms.get(name ?? ''); const v = a && {name: a.name, scheduledTime: a.scheduledTime, periodInMinutes: a.periodInMinutes}; if (cb) cb(v); return Promise.resolve(v); },
    getAll(cb) { const v = [...alarms.values()].map(a => ({name: a.name, scheduledTime: a.scheduledTime, periodInMinutes: a.periodInMinutes})); if (cb) cb(v); return Promise.resolve(v); },
    clear(name, cb) { const a = alarms.get(name ?? ''); if (a) { clearTimeout(a.timer); alarms.delete(name ?? ''); } if (typeof cb === 'function') cb(!!a); return Promise.resolve(!!a); },
    clearAll(cb) { for (const a of alarms.values()) clearTimeout(a.timer); alarms.clear(); if (cb) cb(true); return Promise.resolve(true); },
    onAlarm: alarmOnAlarm,
  };

  const actionApi = () => ({
    setBadgeText: fn('action.setBadgeText'), setBadgeBackgroundColor: fn('action.setBadgeBackgroundColor'),
    setTitle: fn('action.setTitle'), getTitle: fn('action.getTitle'), setPopup: fn('action.setPopup'),
    getPopup: fn('action.getPopup'), setIcon: fn('action.setIcon'), getBadgeText: fn('action.getBadgeText'),
    enable: fn('action.noop'), disable: fn('action.noop'), onClicked: new Ev(),
  });

  const sendMessage = (...args) => {
    // sendMessage([extensionId], message, [options], [callback]); only this extension is reachable.
    const cb = typeof args[args.length - 1] === 'function' ? args.pop() : null;
    if (typeof args[0] === 'string' && args.length >= 2) args.shift();
    const p = call('runtime.sendMessage', [args[0]]);
    return cb ? (p.then(v => { chrome.runtime.lastError = undefined; cb(v); }, e => { chrome.runtime.lastError = {message: e.message}; cb(); chrome.runtime.lastError = undefined; }), undefined) : p;
  };

  Object.assign(chrome, {
    runtime: {
      id: EXT, lastError: undefined,
      getManifest: () => MANIFEST,
      getURL: path => BASE + '/x/' + EXT + '/' + String(path).replace(/^\/+/, ''),
      sendMessage,
      connect() { throw new Error('runtime.connect is not supported in Aries yet'); },
      openOptionsPage: fn('runtime.openOptionsPage'),
      getPlatformInfo: () => Promise.resolve({os: 'linux', arch: 'x86-64', nacl_arch: 'x86-64'}),
      getBrowserInfo: () => Promise.resolve({name: 'Aries', vendor: 'Adrient', version: '0.1', buildID: ''}),
      reload: () => {},
      onMessage, onInstalled: new Ev(), onStartup: new Ev(), onConnect: new Ev(), onSuspend: new Ev(),
    },
    storage: Object.assign({onChanged: storageChanged}, storageAreas),
    i18n: {getMessage, getUILanguage: () => 'en', getAcceptLanguages: () => Promise.resolve(['en'])},
    tabs: {
      query: fn('tabs.query'), get: fn('tabs.get'), create: fn('tabs.create'), update: fn('tabs.update'),
      remove: fn('tabs.remove'), getCurrent: fn('tabs.getCurrent'), executeScript: fn('tabs.executeScript'),
      sendMessage: (tabId, message, ...rest) => call('tabs.sendMessage', [tabId, message, ...rest]),
      onUpdated: new Ev(), onActivated: new Ev(), onRemoved: new Ev(), onCreated: new Ev(),
    },
    scripting: {executeScript: fn('scripting.executeScript'), insertCSS: fn('scripting.insertCSS'), removeCSS: fn('scripting.removeCSS')},
    alarms: alarmApi,
    action: actionApi(), browserAction: actionApi(),
    declarativeNetRequest: {
      updateDynamicRules: fn('declarativeNetRequest.updateDynamicRules'),
      getDynamicRules: fn('declarativeNetRequest.getDynamicRules'),
      updateEnabledRulesets: fn('declarativeNetRequest.updateEnabledRulesets'),
      getEnabledRulesets: fn('declarativeNetRequest.getEnabledRulesets'),
    },
    permissions: {
      contains: fn('permissions.contains'), getAll: fn('permissions.getAll'),
      request: () => Promise.resolve(false), remove: () => Promise.resolve(false),
    },
    windows: {getCurrent: () => Promise.resolve({id: 1, focused: true, type: 'normal', state: 'normal'}), WINDOW_ID_CURRENT: -2, WINDOW_ID_NONE: -1},
    extension: {getURL: p => chrome.runtime.getURL(p), inIncognitoContext: false},
    management: {getSelf: () => Promise.resolve({id: EXT, name: MANIFEST.name, version: MANIFEST.version, enabled: true})},
    contextMenus: {create: () => 0, update: () => {}, remove: () => {}, removeAll: () => {}, onClicked: new Ev()},
    commands: {onCommand: new Ev(), getAll: () => Promise.resolve([])},
  });
  chrome.menus = chrome.contextMenus;
  if (MANIFEST.manifest_version === 3) delete chrome.browserAction;
  else delete chrome.scripting;

  ready = (async () => {
    ctxId = await post('ctx.register', []);
    pollLoop();
  })();

  // Background pages of MV3 extensions stand in for a service worker.
  if (KIND === 'bg' && MANIFEST.manifest_version === 3) {
    globalThis.skipWaiting = () => Promise.resolve();
    globalThis.clients = {claim: () => Promise.resolve(), matchAll: () => Promise.resolve([])};
    globalThis.registration = {scope: BASE + '/x/' + EXT + '/'};
    addEventListener('load', () => {
      for (const type of ['install', 'activate']) {
        const ev = new Event(type);
        ev.waitUntil = () => {};
        dispatchEvent(ev);
      }
    });
  }

  // Content scripts get the API as function arguments instead of globals:
  // there is no separate JavaScript world yet, and the page must not see it.
  const target = KIND === 'content' ? null : globalThis;
  if (target) { target.chrome = chrome; target.browser = chrome; }
  return chrome;
})();
