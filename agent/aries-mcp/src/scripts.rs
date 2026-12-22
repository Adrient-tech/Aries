//! Page-side scripts for the MCP tools.
//!
//! Each tool builds one synchronous script: a shared prelude (element refs,
//! page tree, risk detection, console and network capture), the tool's
//! arguments as one JSON literal, and the tool's body. Arguments are always
//! passed as JSON, never spliced into code, so text from a client or a page
//! cannot break out of the script.
//!
//! Scripts return plain JSON. A failure is `{"error": code, "message": text}`.

use serde_json::{Map, Value, json};

use crate::host::KeyPress;

/// Shared helpers. Installed once per document on `window.__ariesMcp`.
const PRELUDE: &str = r####"
const A = (function () {
  const W = window;
  if (W.__ariesMcp && W.__ariesMcp.v === 1) return W.__ariesMcp;
  const A = { v: 1, n: 1, refs: new Map(), ids: new WeakMap(), logs: [], net: [], started: Date.now() };
  const fmt = (x) => {
    try {
      if (typeof x === 'string') return x;
      if (x instanceof Error) return x.stack || String(x);
      return JSON.stringify(x);
    } catch (e) { return String(x); }
  };
  const pushLog = (level, text) => {
    A.logs.push({ level: level, at: Date.now(), text: String(text).slice(0, 2000) });
    if (A.logs.length > 500) A.logs.shift();
  };
  ['log', 'info', 'warn', 'error', 'debug'].forEach((level) => {
    const orig = console[level];
    if (typeof orig !== 'function') return;
    console[level] = function () {
      try { pushLog(level, Array.prototype.map.call(arguments, fmt).join(' ')); } catch (e) {}
      return orig.apply(this, arguments);
    };
  });
  W.addEventListener('error', (e) => pushLog('error', 'Uncaught ' + (e.message || '') + ' at ' + (e.filename || '') + ':' + (e.lineno || 0)));
  W.addEventListener('unhandledrejection', (e) => pushLog('error', 'Unhandled rejection: ' + fmt(e.reason)));
  const pushNet = (entry) => { A.net.push(entry); if (A.net.length > 500) A.net.shift(); };
  if (typeof W.fetch === 'function') {
    const of = W.fetch;
    W.fetch = function (input, init) {
      const t0 = Date.now();
      let url = ''; let method = 'GET';
      try {
        url = typeof input === 'string' ? input : ((input && input.url) || String(input));
        method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
      } catch (e) {}
      url = String(url).slice(0, 500);
      return of.apply(this, arguments).then(
        (r) => { pushNet({ kind: 'fetch', method: method, url: url, status: r.status, ok: r.ok, ms: Date.now() - t0, at: t0 }); return r; },
        (err) => { pushNet({ kind: 'fetch', method: method, url: url, status: 0, ok: false, error: String(err), ms: Date.now() - t0, at: t0 }); throw err; }
      );
    };
  }
  if (W.XMLHttpRequest) {
    const xo = W.XMLHttpRequest.prototype.open;
    const xs = W.XMLHttpRequest.prototype.send;
    W.XMLHttpRequest.prototype.open = function (m, u) {
      this.__am = { method: String(m).toUpperCase(), url: String(u).slice(0, 500) };
      return xo.apply(this, arguments);
    };
    W.XMLHttpRequest.prototype.send = function () {
      const t0 = Date.now();
      this.addEventListener('loadend', () => {
        const i = this.__am || {};
        pushNet({ kind: 'xhr', method: i.method, url: i.url, status: this.status, ok: this.status >= 200 && this.status < 400, ms: Date.now() - t0, at: t0 });
      });
      return xs.apply(this, arguments);
    };
  }

  A.text = (el, max) => {
    let t = '';
    try { t = el.innerText || el.textContent || ''; } catch (e) {}
    return t.replace(/\s+/g, ' ').trim().slice(0, max || 120);
  };
  A.visible = (el) => {
    if (el.hidden || el.getAttribute('aria-hidden') === 'true') return false;
    let cs;
    try { cs = getComputedStyle(el); } catch (e) { return true; }
    return cs.display !== 'none' && cs.visibility !== 'hidden';
  };
  A.role = (el) => {
    const explicit = el.getAttribute('role');
    if (explicit && explicit.trim()) return explicit.trim().split(/\s+/)[0];
    const t = el.localName;
    switch (t) {
      case 'a': return el.hasAttribute('href') ? 'link' : null;
      case 'button': case 'summary': return 'button';
      case 'input': {
        const ty = (el.getAttribute('type') || 'text').toLowerCase();
        if (ty === 'hidden') return null;
        if (ty === 'checkbox' || ty === 'radio') return ty;
        if (ty === 'submit' || ty === 'button' || ty === 'reset' || ty === 'image') return 'button';
        if (ty === 'range') return 'slider';
        if (ty === 'search') return 'searchbox';
        if (ty === 'number') return 'spinbutton';
        return 'textbox';
      }
      case 'textarea': return 'textbox';
      case 'select': return el.multiple ? 'listbox' : 'combobox';
      case 'option': return 'option';
      case 'img': return el.getAttribute('alt') === '' ? null : 'img';
      case 'h1': case 'h2': case 'h3': case 'h4': case 'h5': case 'h6': return 'heading';
      case 'nav': return 'navigation';
      case 'main': return 'main';
      case 'header': return 'banner';
      case 'footer': return 'contentinfo';
      case 'aside': return 'complementary';
      case 'form': return 'form';
      case 'ul': case 'ol': return 'list';
      case 'li': return 'listitem';
      case 'table': return 'table';
      case 'tr': return 'row';
      case 'td': return 'cell';
      case 'th': return 'columnheader';
      case 'dialog': return 'dialog';
      case 'section': return (el.getAttribute('aria-label') || el.getAttribute('aria-labelledby')) ? 'region' : null;
      default: return (el.isContentEditable && el.hasAttribute('contenteditable')) ? 'textbox' : null;
    }
  };
  A.ariaName = (el) => {
    const aria = el.getAttribute('aria-label');
    if (aria && aria.trim()) return aria.trim().slice(0, 120);
    const by = el.getAttribute('aria-labelledby');
    if (by) {
      const t = by.split(/\s+/).map((id) => { const n = document.getElementById(id); return n ? A.text(n, 80) : ''; }).filter(Boolean).join(' ');
      if (t) return t.slice(0, 120);
    }
    return '';
  };
  A.name = (el) => {
    const given = A.ariaName(el);
    if (given) return given;
    const tag = el.localName;
    if (tag === 'img') return (el.getAttribute('alt') || '').trim().slice(0, 120);
    if (tag === 'input' || tag === 'textarea' || tag === 'select') {
      const ty = (el.getAttribute('type') || '').toLowerCase();
      if (ty === 'submit' || ty === 'button' || ty === 'reset') return String(el.value || ty).slice(0, 120);
      if (el.labels && el.labels.length) {
        const t = Array.prototype.map.call(el.labels, (l) => A.text(l, 80)).join(' ').trim();
        if (t) return t.slice(0, 120);
      }
      return String(el.getAttribute('placeholder') || el.getAttribute('title') || el.name || '').trim().slice(0, 120);
    }
    const t = A.text(el, 120);
    if (t) return t;
    const title = el.getAttribute('title');
    return title ? title.trim().slice(0, 120) : '';
  };
  A.contentRoles = ['link', 'button', 'heading', 'option', 'tab', 'menuitem', 'columnheader', 'switch'];
  A.leafRoles = ['link', 'button', 'heading', 'option', 'tab', 'menuitem', 'columnheader', 'switch', 'textbox', 'searchbox', 'combobox', 'listbox', 'checkbox', 'radio', 'slider', 'spinbutton', 'img'];
  A.interactiveSel = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[role=option],[role=switch],[role=combobox],[role=textbox],[role=searchbox],[role=slider],[contenteditable=""],[contenteditable="true"],[onclick]';
  A.interactive = (el) => el.matches(A.interactiveSel);
  A.ref = (el) => {
    let id = A.ids.get(el);
    if (!id) {
      if (A.refs.size > 20000) { A.refs.clear(); }
      id = 'e' + (A.n++);
      A.ids.set(el, id);
      A.refs.set(id, new WeakRef(el));
    }
    return id;
  };
  A.describe = (el) => {
    const r = A.role(el) || el.localName;
    return r + ' ' + JSON.stringify(A.name(el).slice(0, 60));
  };
  A.find = (a) => {
    if (a && a.ref) {
      const w = A.refs.get(String(a.ref));
      const el = w && w.deref();
      if (!el || !el.isConnected) return { error: 'ref_stale', message: 'Element ref ' + a.ref + ' is not on the page any more. Take a new snapshot.' };
      return { el: el };
    }
    if (a && a.selector) {
      let el = null;
      try { el = document.querySelector(a.selector); } catch (e) { return { error: 'bad_selector', message: String(e.message || e) }; }
      if (!el) return { error: 'not_found', message: 'No element matches ' + a.selector };
      return { el: el };
    }
    return { error: 'missing_target', message: 'Give "ref" from a snapshot or a CSS "selector".' };
  };
  A.hidden = (el) => {
    const ty = (el.getAttribute('type') || '').toLowerCase();
    return ty === 'password' || /^cc-/i.test(el.getAttribute('autocomplete') || '');
  };
  A.attrs = (el, role) => {
    const out = [];
    const tag = el.localName;
    if (role === 'heading') {
      const m = /^h([1-6])$/.exec(tag);
      if (m) out.push('level=' + m[1]);
    }
    if (role === 'link') out.push('href=' + JSON.stringify((el.getAttribute('href') || '').slice(0, 160)));
    if (tag === 'input' || tag === 'textarea' || tag === 'select') {
      const ty = (el.getAttribute('type') || 'text').toLowerCase();
      if (ty === 'checkbox' || ty === 'radio') {
        if (el.checked) out.push('checked');
      } else if (tag !== 'select') {
        if (A.hidden(el)) out.push('value=' + (el.value ? '"[hidden, ' + el.value.length + ' chars]"' : '""'));
        else if (ty !== 'submit' && ty !== 'button' && ty !== 'reset' && ty !== 'image') out.push('value=' + JSON.stringify(String(el.value || '').slice(0, 120)));
      }
      if (tag === 'input' && ty !== 'text') out.push('type=' + ty);
      if (el.disabled) out.push('disabled');
      if (el.required) out.push('required');
      if (el.readOnly) out.push('readonly');
      if (tag === 'select') {
        const opts = Array.prototype.slice.call(el.options, 0, 30).map((o) => (o.selected ? '*' : '') + String(o.label || o.text || '').trim().slice(0, 60));
        out.push('options=' + JSON.stringify(opts));
      }
    } else if (el.disabled) {
      out.push('disabled');
    }
    ['aria-expanded', 'aria-checked', 'aria-selected', 'aria-pressed'].forEach((n) => {
      const v = el.getAttribute(n);
      if (v !== null) out.push(n.slice(5) + '=' + v);
    });
    if (document.activeElement === el) out.push('focused');
    return out;
  };
  A.tree = (root, opts) => {
    const lines = [];
    const state = { count: 0, truncated: false };
    const SKIP = { script: 1, style: 1, noscript: 1, template: 1, head: 1, meta: 1, link: 1, svg: 1, canvas: 1 };
    const push = (depth, text) => { lines.push('  '.repeat(Math.min(depth, 30)) + '- ' + text); state.count++; };
    const walk = (node, depth) => {
      if (state.count >= opts.max) { state.truncated = true; return; }
      if (node.nodeType === 3) {
        if (opts.interactiveOnly) return;
        const t = node.nodeValue.replace(/\s+/g, ' ').trim();
        if (t) push(depth, 'text ' + JSON.stringify(t.slice(0, 200)));
        return;
      }
      if (node.nodeType !== 1) return;
      const el = node;
      if (SKIP[el.localName] || !A.visible(el)) return;
      const role = A.role(el);
      const interactive = A.interactive(el);
      let next = depth;
      let stop = false;
      if (role || interactive) {
        const name = A.contentRoles.indexOf(role) >= 0 || A.leafRoles.indexOf(role) >= 0 ? A.name(el) : A.ariaName(el);
        let line = (role || el.localName) + (name ? ' ' + JSON.stringify(name) : '');
        const attrs = A.attrs(el, role);
        if (attrs.length) line += ' [' + attrs.join(' ') + ']';
        if (interactive) line += ' [ref=' + A.ref(el) + ']';
        if (!opts.interactiveOnly || interactive) { push(depth, line); next = depth + 1; }
        stop = A.leafRoles.indexOf(role) >= 0;
      }
      if (stop) return;
      if (el.shadowRoot) Array.prototype.forEach.call(el.shadowRoot.childNodes, (c) => walk(c, next));
      Array.prototype.forEach.call(el.childNodes, (c) => walk(c, next));
    };
    walk(root, 0);
    return { lines: lines, count: state.count, truncated: state.truncated };
  };

  A.RANK = { none: 0, form_submit: 1, download: 2, login: 3, payment: 4 };
  A.maxRisk = (a, b) => (A.RANK[b.kind] > A.RANK[a.kind] ? b : a);
  A.risk = (el, act) => {
    const none = { kind: 'none', label: '' };
    if (!el || !el.localName) return none;
    const tag = el.localName;
    const ty = (el.getAttribute('type') || '').toLowerCase();
    const form = el.form || el.closest('form');
    const label = A.name(el).slice(0, 60);
    const payRe = /\b(pay|buy|purchase|checkout|check out|place order|order now|subscribe|donate|complete order|confirm order)\b/i;
    const loginRe = /\b(log ?in|sign ?in|sign ?on|authenticate)\b/i;
    const dlRe = /\.(zip|exe|msi|dmg|pkg|deb|rpm|apk|iso|7z|rar|tar|gz|bz2|xz|bin|pdf|docx?|xlsx?|pptx?|csv)$/i;
    const cardSel = 'input[autocomplete^="cc-"],input[name*="card" i],input[name*="cvv" i],input[name*="cvc" i],input[id*="card" i]';
    const formRisk = (f, text) => {
      if (f && f.querySelector(cardSel)) return { kind: 'payment', label: text };
      if (text && payRe.test(text)) return { kind: 'payment', label: text };
      if (f && f.querySelector('input[type=password]')) return { kind: 'login', label: text };
      if (text && loginRe.test(text)) return { kind: 'login', label: text };
      return { kind: 'form_submit', label: text };
    };
    if (act === 'type') {
      if (ty === 'password') return { kind: 'login', label: label };
      const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
      if (ac.indexOf('cc-') === 0 || /card|cvv|cvc/i.test(String(el.name || '') + String(el.id || ''))) return { kind: 'payment', label: label };
      return none;
    }
    if (act === 'enter') {
      if (tag === 'textarea') return none;
      if (form && tag === 'input') {
        const b = form.querySelector('button[type=submit],input[type=submit],button:not([type])');
        return formRisk(form, b ? A.name(b).slice(0, 60) : '');
      }
    }
    const a = el.closest('a[href],a[download]');
    if (a) {
      if (a.hasAttribute('download')) return { kind: 'download', label: A.name(a).slice(0, 60) };
      let p = '';
      try { p = new URL(a.href, location.href).pathname; } catch (e) {}
      if (dlRe.test(p)) return { kind: 'download', label: A.name(a).slice(0, 60) };
    }
    const submitter = el.closest('button,input');
    if (submitter && (submitter.form || form)) {
      const sty = (submitter.getAttribute('type') || (submitter.localName === 'button' ? 'submit' : '')).toLowerCase();
      if (sty === 'submit' || sty === 'image') return formRisk(submitter.form || form, A.name(submitter).slice(0, 60));
    }
    const c = el.closest('button,[role=button],a,input[type=button]');
    if (c) {
      const text = A.name(c).slice(0, 60);
      if (payRe.test(text)) return { kind: 'payment', label: text };
      if (loginRe.test(text)) return { kind: 'login', label: text };
    }
    return none;
  };
  A.changed = (risk, approved) => risk.kind !== 'none' && (approved || []).indexOf(risk.kind) < 0;
  A.setValue = (el, value) => {
    const tag = el.localName;
    const proto = tag === 'textarea' ? W.HTMLTextAreaElement.prototype : W.HTMLInputElement.prototype;
    const d = Object.getOwnPropertyDescriptor(proto, 'value');
    if (d && d.set) d.set.call(el, value); else el.value = value;
  };
  A.editable = (el) => el.localName === 'textarea' || (el.localName === 'input' && ['checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'file', 'range', 'color'].indexOf((el.type || '').toLowerCase()) < 0) || el.isContentEditable;
  A.insert = (el, text) => {
    if (el.localName === 'input' || el.localName === 'textarea') {
      const v = String(el.value || '');
      let s = v.length; let e = v.length;
      try { if (el.selectionStart !== null) { s = el.selectionStart; e = el.selectionEnd; } } catch (x) {}
      A.setValue(el, v.slice(0, s) + text + v.slice(e));
      try { el.setSelectionRange(s + text.length, s + text.length); } catch (x) {}
    } else {
      el.textContent = (el.textContent || '') + text;
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
  };
  A.submitForm = (el) => {
    const f = el.form || el.closest('form');
    if (!f) return;
    if (typeof f.requestSubmit === 'function') f.requestSubmit(); else f.submit();
  };
  A.focusNext = (el, back) => {
    const all = Array.prototype.filter.call(document.querySelectorAll('a[href],button,input:not([type=hidden]),select,textarea,[tabindex]'), (n) => !n.disabled && n.tabIndex >= 0 && A.visible(n));
    const i = all.indexOf(el);
    const n = all[(i + (back ? -1 : 1) + all.length) % all.length];
    if (n && n.focus) n.focus();
  };
  W.__ariesMcp = A;
  return A;
})();
"####;

const SNAPSHOT: &str = r####"
let root = document.body || document.documentElement;
if (ARGS.selector || ARGS.ref) {
  const f = A.find(ARGS);
  if (f.error) return f;
  root = f.el;
}
const r = A.tree(root, { max: ARGS.max_nodes || 1500, interactiveOnly: !!ARGS.interactive_only });
let tree = r.lines.join('\n');
if (tree.length > 80000) { tree = tree.slice(0, 80000) + '\n[... cut]'; r.truncated = true; }
return { url: location.href, title: document.title || '', tree: tree, nodes: r.count, truncated: r.truncated };
"####;

const CLICK: &str = r####"
const f = A.find(ARGS);
if (f.error) return f;
const el = f.el;
const risk = A.risk(el, 'click');
const target = A.describe(el);
if (ARGS.probe) return { ok: true, risk: risk, target: target };
if (el.disabled || el.getAttribute('aria-disabled') === 'true') return { error: 'disabled', message: 'The element is disabled: ' + target };
if (A.changed(risk, ARGS.approved)) return { error: 'risk_changed', message: 'The element now looks like a ' + risk.kind + ' action. Run the tool again.' };
try { el.scrollIntoView({ block: 'center', inline: 'center' }); } catch (e) {}
const fire = (type) => el.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, view: window, detail: 1 }));
['pointerover', 'mouseover', 'pointerdown', 'mousedown'].forEach(fire);
if (el.focus) el.focus();
['pointerup', 'mouseup'].forEach(fire);
el.click();
if (ARGS.double) { el.click(); fire('dblclick'); }
return { ok: true, target: target, url: location.href };
"####;

const TYPE: &str = r####"
const f = A.find(ARGS);
if (f.error) return f;
const el = f.el;
const text = String(ARGS.text == null ? '' : ARGS.text);
let risk = A.risk(el, 'type');
if (ARGS.submit) risk = A.maxRisk(risk, A.risk(el, 'enter'));
const target = A.describe(el);
if (ARGS.probe) return { ok: true, risk: risk, target: target };
if (A.changed(risk, ARGS.approved)) return { error: 'risk_changed', message: 'The field now looks like a ' + risk.kind + ' action. Run the tool again.' };
if (el.disabled || el.readOnly) return { error: 'disabled', message: 'The field cannot be edited: ' + target };
if (!A.editable(el)) return { error: 'not_editable', message: 'The element is not a text field: ' + target };
if (el.focus) el.focus();
if (el.localName === 'input' || el.localName === 'textarea') {
  A.setValue(el, ARGS.clear === false ? String(el.value || '') + text : text);
  el.dispatchEvent(new Event('input', { bubbles: true }));
  el.dispatchEvent(new Event('change', { bubbles: true }));
} else {
  el.textContent = (ARGS.clear === false ? (el.textContent || '') : '') + text;
  el.dispatchEvent(new Event('input', { bubbles: true }));
}
if (ARGS.submit) {
  const o = { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, bubbles: true, cancelable: true };
  const go = el.dispatchEvent(new KeyboardEvent('keydown', o));
  el.dispatchEvent(new KeyboardEvent('keypress', o));
  el.dispatchEvent(new KeyboardEvent('keyup', o));
  if (go) A.submitForm(el);
}
return { ok: true, target: target, length: text.length, submitted: !!ARGS.submit };
"####;

const PRESS_KEY: &str = r####"
let el;
if (ARGS.ref || ARGS.selector) {
  const f = A.find(ARGS);
  if (f.error) return f;
  el = f.el;
} else {
  el = document.activeElement || document.body;
}
let risk = { kind: 'none', label: '' };
if (ARGS.key === 'Enter') risk = A.risk(el, 'enter');
const target = A.describe(el);
if (ARGS.probe) return { ok: true, risk: risk, target: target };
if (A.changed(risk, ARGS.approved)) return { error: 'risk_changed', message: 'The key press now looks like a ' + risk.kind + ' action. Run the tool again.' };
if (ARGS.mode === 'focus') { if (el.focus) el.focus(); return { ok: true, target: target }; }
if ((ARGS.ref || ARGS.selector) && el.focus) el.focus();
const k = String(ARGS.key);
const o = { key: k, code: k.length === 1 ? (/[a-z]/i.test(k) ? 'Key' + k.toUpperCase() : (/[0-9]/.test(k) ? 'Digit' + k : '')) : k, bubbles: true, cancelable: true, ctrlKey: !!ARGS.control, shiftKey: !!ARGS.shift, altKey: !!ARGS.alt, metaKey: !!ARGS.meta };
const go = el.dispatchEvent(new KeyboardEvent('keydown', o));
if (k.length === 1) el.dispatchEvent(new KeyboardEvent('keypress', o));
if (go) {
  const tag = el.localName;
  const ty = String(el.type || '').toLowerCase();
  if (k === 'Enter') {
    if (tag === 'textarea' || el.isContentEditable) A.insert(el, '\n');
    else if (tag === 'input' && ['checkbox', 'radio', 'button', 'submit', 'reset'].indexOf(ty) < 0) A.submitForm(el);
    else if (tag === 'button' || tag === 'a' || tag === 'summary' || tag === 'input' || el.getAttribute('role') === 'button') el.click();
  } else if (k === ' ' && (tag === 'button' || (tag === 'input' && ['checkbox', 'radio', 'button', 'submit'].indexOf(ty) >= 0))) {
    el.click();
  } else if (k.length === 1 && !ARGS.control && !ARGS.meta && A.editable(el)) {
    A.insert(el, k);
  } else if (k === 'Backspace' && A.editable(el) && (tag === 'input' || tag === 'textarea')) {
    const v = String(el.value || '');
    A.setValue(el, v.slice(0, -1));
    el.dispatchEvent(new Event('input', { bubbles: true }));
  } else if (k === 'Tab') {
    A.focusNext(el, !!ARGS.shift);
  }
}
el.dispatchEvent(new KeyboardEvent('keyup', o));
return { ok: true, target: target, key: k };
"####;

const SCROLL: &str = r####"
let target = null;
if (ARGS.ref || ARGS.selector) {
  const f = A.find(ARGS);
  if (f.error) return f;
  target = f.el;
}
const root = document.scrollingElement || document.documentElement;
const pos = () => ({ x: Math.round(window.scrollX || 0), y: Math.round(window.scrollY || 0), max_y: Math.max(0, Math.round(root.scrollHeight - window.innerHeight)) });
if (target && !ARGS.dx && !ARGS.dy && !ARGS.to) {
  target.scrollIntoView({ block: 'center', inline: 'center' });
  return Object.assign({ ok: true, scrolled: 'element into view' }, pos());
}
if (ARGS.to === 'top') {
  if (target) target.scrollTop = 0; else window.scrollTo(window.scrollX || 0, 0);
} else if (ARGS.to === 'bottom') {
  if (target) target.scrollTop = target.scrollHeight; else window.scrollTo(window.scrollX || 0, root.scrollHeight);
} else if (target) {
  target.scrollBy(ARGS.dx || 0, ARGS.dy || 0);
} else {
  window.scrollBy(ARGS.dx || 0, ARGS.dy || 0);
}
return Object.assign({ ok: true }, pos());
"####;

const HOVER: &str = r####"
const f = A.find(ARGS);
if (f.error) return f;
const el = f.el;
try { el.scrollIntoView({ block: 'center', inline: 'center' }); } catch (e) {}
const r = el.getBoundingClientRect();
const init = { bubbles: true, cancelable: true, view: window, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2 };
['pointerover', 'mouseover', 'pointerenter', 'mouseenter', 'pointermove', 'mousemove'].forEach((t) => el.dispatchEvent(new MouseEvent(t, init)));
return { ok: true, target: A.describe(el) };
"####;

const SELECT_OPTION: &str = r####"
const f = A.find(ARGS);
if (f.error) return f;
const el = f.el;
if (el.localName !== 'select') return { error: 'not_select', message: 'The element is not a select: ' + A.describe(el) };
const wanted = (ARGS.values || []).map(String);
const options = Array.prototype.slice.call(el.options);
const picked = [];
const missing = [];
wanted.forEach((w) => {
  const o = options.find((x) => x.value === w) || options.find((x) => String(x.label || x.text).trim() === w);
  if (o) picked.push(o); else missing.push(w);
});
if (missing.length) return { error: 'option_not_found', message: 'No option matches: ' + missing.join(', ') };
if (!el.multiple && picked.length > 1) return { error: 'too_many_values', message: 'This select accepts one value.' };
options.forEach((o) => { o.selected = picked.indexOf(o) >= 0; });
el.dispatchEvent(new Event('input', { bubbles: true }));
el.dispatchEvent(new Event('change', { bubbles: true }));
return { ok: true, selected: Array.prototype.map.call(el.selectedOptions, (o) => o.value) };
"####;

const FILL_FORM: &str = r####"
const results = [];
const targets = [];
let risk = { kind: 'none', label: '' };
(ARGS.fields || []).forEach((fld) => {
  const f = A.find(fld);
  const id = fld.ref || fld.selector || '?';
  if (f.error) { results.push({ target: id, error: f.error, message: f.message }); return; }
  targets.push({ fld: fld, el: f.el, id: id });
  risk = A.maxRisk(risk, A.risk(f.el, 'type'));
});
let submitEl = null;
if (ARGS.submit) {
  const s = A.find(ARGS.submit);
  if (s.error) results.push({ target: 'submit', error: s.error, message: s.message });
  else { submitEl = s.el; risk = A.maxRisk(risk, A.risk(s.el, 'click')); }
}
if (results.length) return { error: 'field_errors', message: 'Nothing was changed. Some fields could not be used.', results: results };
if (ARGS.probe) return { ok: true, risk: risk, count: targets.length, target: targets.length + ' field(s)' + (submitEl ? ' and submit ' + A.describe(submitEl) : '') };
if (A.changed(risk, ARGS.approved)) return { error: 'risk_changed', message: 'The form now looks like a ' + risk.kind + ' action. Run the tool again.' };
const done = [];
for (const t of targets) {
  const el = t.el; const v = t.fld.value; const tag = el.localName; const ty = String(el.type || '').toLowerCase();
  if (el.disabled || el.readOnly) { done.push({ target: t.id, error: 'disabled' }); continue; }
  if (tag === 'input' && (ty === 'checkbox' || ty === 'radio')) {
    const want = v === true || v === 'true' || v === 'on' || v === 1;
    if (el.checked !== want) el.click();
    done.push({ target: t.id, ok: true, checked: el.checked });
  } else if (tag === 'select') {
    const o = Array.prototype.find.call(el.options, (x) => x.value === String(v) || String(x.label || x.text).trim() === String(v));
    if (!o) { done.push({ target: t.id, error: 'option_not_found' }); continue; }
    Array.prototype.forEach.call(el.options, (x) => { x.selected = (x === o); });
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    done.push({ target: t.id, ok: true });
  } else if (A.editable(el)) {
    if (el.focus) el.focus();
    if (tag === 'input' || tag === 'textarea') {
      A.setValue(el, String(v == null ? '' : v));
      el.dispatchEvent(new Event('input', { bubbles: true }));
      el.dispatchEvent(new Event('change', { bubbles: true }));
    } else {
      el.textContent = String(v == null ? '' : v);
      el.dispatchEvent(new Event('input', { bubbles: true }));
    }
    done.push({ target: t.id, ok: true });
  } else {
    done.push({ target: t.id, error: 'not_editable' });
  }
}
let submitted = false;
if (submitEl) { submitEl.click(); submitted = true; }
return { ok: true, results: done, submitted: submitted };
"####;

const GET_TEXT: &str = r####"
let el = document.body || document.documentElement;
if (ARGS.ref || ARGS.selector) {
  const f = A.find(ARGS);
  if (f.error) return f;
  el = f.el;
}
const max = Math.min(Math.max(ARGS.max_chars || 20000, 100), 100000);
let t = '';
try { t = el.innerText || el.textContent || ''; } catch (e) {}
t = t.replace(/\n{3,}/g, '\n\n').trim();
const cut = t.length > max;
return { url: location.href, title: document.title || '', text: cut ? t.slice(0, max) : t, truncated: cut, length: t.length };
"####;

const GET_HTML: &str = r####"
let el = document.documentElement;
if (ARGS.ref || ARGS.selector) {
  const f = A.find(ARGS);
  if (f.error) return f;
  el = f.el;
}
const max = Math.min(Math.max(ARGS.max_chars || 30000, 200), 200000);
const clone = el.cloneNode(true);
Array.prototype.forEach.call(clone.querySelectorAll ? clone.querySelectorAll('script,style,noscript,template,svg,link,meta,iframe,canvas,object,embed') : [], (n) => n.remove());
const comments = [];
const walker = document.createTreeWalker(clone, NodeFilter.SHOW_COMMENT);
while (walker.nextNode()) comments.push(walker.currentNode);
comments.forEach((c) => c.parentNode && c.parentNode.removeChild(c));
const KEEP = ['id', 'class', 'href', 'src', 'alt', 'title', 'name', 'type', 'value', 'placeholder', 'role', 'for', 'action', 'method', 'checked', 'selected', 'disabled', 'required', 'target', 'rel', 'colspan', 'rowspan', 'lang'];
const all = [clone].concat(clone.querySelectorAll ? Array.prototype.slice.call(clone.querySelectorAll('*')) : []);
all.forEach((n) => {
  if (!n.attributes) return;
  const secret = n.localName === 'input' && A.hidden(n);
  Array.prototype.slice.call(n.attributes).forEach((a) => {
    const nm = a.name.toLowerCase();
    if (!(KEEP.indexOf(nm) >= 0 || nm.indexOf('aria-') === 0)) { n.removeAttribute(a.name); return; }
    if (nm === 'value' && secret) { n.removeAttribute(a.name); return; }
    if ((nm === 'src' || nm === 'href') && /^data:/i.test(a.value)) { n.setAttribute(a.name, '[data-uri]'); return; }
    if (nm === 'href' && /^javascript:/i.test(a.value)) { n.removeAttribute(a.name); return; }
    if (nm === 'class' && a.value.length > 80) n.setAttribute('class', a.value.slice(0, 80));
    if (a.value.length > 300) n.setAttribute(a.name, a.value.slice(0, 300));
  });
});
let html = (clone.outerHTML || '').replace(/\s+/g, ' ').replace(/> </g, '><').trim();
const cut = html.length > max;
return { url: location.href, html: cut ? html.slice(0, max) : html, truncated: cut, length: html.length };
"####;

const CONSOLE: &str = r####"
const level = ARGS.level ? String(ARGS.level) : null;
const rows = A.logs.filter((l) => !level || l.level === level);
const limit = Math.min(Math.max(ARGS.limit || 100, 1), 500);
const out = { logs: rows.slice(-limit), total: rows.length, capturing_for_ms: Date.now() - A.started, note: 'Messages are captured from the first MCP call on this page.' };
if (ARGS.clear) A.logs.length = 0;
return out;
"####;

const NETWORK: &str = r####"
const contains = ARGS.url_contains ? String(ARGS.url_contains) : null;
const limit = Math.min(Math.max(ARGS.limit || 100, 1), 500);
let rows = A.net.map((n) => Object.assign({ source: 'script' }, n));
try {
  performance.getEntriesByType('resource').forEach((e) => {
    rows.push({ source: 'timing', kind: e.initiatorType || 'resource', method: 'GET', url: String(e.name).slice(0, 500), ms: Math.round(e.duration), bytes: e.transferSize || 0, at: Math.round(performance.timeOrigin + e.startTime) });
  });
} catch (e) {}
if (contains) rows = rows.filter((r) => String(r.url).indexOf(contains) >= 0);
rows.sort((a, b) => (a.at || 0) - (b.at || 0));
const out = { requests: rows.slice(-limit), total: rows.length, note: 'source=script: fetch and XHR seen since the first MCP call on this page, with status. source=timing: resource timing entries (no status).' };
if (ARGS.clear) A.net.length = 0;
return out;
"####;

const PAGE_INFO: &str = r####"
const root = document.scrollingElement || document.documentElement;
const active = document.activeElement && document.activeElement !== document.body ? A.describe(document.activeElement) : null;
let sel = '';
try { sel = String(window.getSelection ? window.getSelection() : '').slice(0, 300); } catch (e) {}
return {
  url: location.href, title: document.title || '', ready_state: document.readyState,
  referrer: document.referrer || '', language: document.documentElement.lang || '',
  viewport: { width: window.innerWidth, height: window.innerHeight, scroll_x: Math.round(window.scrollX || 0), scroll_y: Math.round(window.scrollY || 0), page_height: root.scrollHeight },
  counts: { links: document.links.length, forms: document.forms.length, images: document.images.length, inputs: document.querySelectorAll('input,select,textarea').length, buttons: document.querySelectorAll('button,[role=button]').length },
  has_password_field: !!document.querySelector('input[type=password]'),
  focused: active, selection: sel
};
"####;

const HTTP_REPLAY: &str = r####"
const url = String(ARGS.url || '');
const method = String(ARGS.method || 'GET').toUpperCase();
if (!url) return { error: 'missing_url', message: 'url is required' };
const t0 = Date.now();
try {
  const xhr = new XMLHttpRequest();
  xhr.open(method, url, false);
  if (ARGS.credentials !== false) xhr.withCredentials = true;
  if (ARGS.headers && typeof ARGS.headers === 'object') {
    Object.keys(ARGS.headers).forEach((k) => {
      try { xhr.setRequestHeader(k, String(ARGS.headers[k])); } catch (e) {}
    });
  }
  xhr.send(ARGS.body == null ? null : String(ARGS.body));
  return {
    ok: true,
    url: xhr.responseURL || url,
    method: method,
    status: xhr.status,
    status_text: xhr.statusText || '',
    headers: String(xhr.getAllResponseHeaders() || '').slice(0, 8192),
    body: String(xhr.responseText || '').slice(0, 32768),
    truncated: String(xhr.responseText || '').length > 32768,
    ms: Date.now() - t0
  };
} catch (e) {
  return { error: 'replay_failed', message: String(e && e.message ? e.message : e), ms: Date.now() - t0 };
}
"####;

const CHECK: &str = r####"
const body = (document.body && (document.body.innerText || document.body.textContent)) || '';
let found = null;
if (ARGS.selector) { try { found = !!document.querySelector(ARGS.selector); } catch (e) { return { error: 'bad_selector', message: String(e.message || e) }; } }
return {
  ready_state: document.readyState, url: location.href,
  text_found: ARGS.text ? body.indexOf(String(ARGS.text)) >= 0 : null,
  text_gone: ARGS.text_gone ? body.indexOf(String(ARGS.text_gone)) < 0 : null,
  selector_found: found
};
"####;

const READY: &str = r####"
return { ready_state: document.readyState, url: location.href, title: document.title || '' };
"####;

const STORAGE_INSPECT: &str = r####"
const maxEntries = Math.max(1, Math.min(200, Number(ARGS.max_entries) || 100));
const cookies = [];
try {
  const raw = document.cookie || '';
  if (raw) {
    raw.split(';').forEach((part) => {
      if (cookies.length >= maxEntries) return;
      const eq = part.indexOf('=');
      const name = (eq >= 0 ? part.slice(0, eq) : part).trim();
      const val = (eq >= 0 ? part.slice(eq + 1) : '').trim();
      if (name) cookies.push({ name: name, value: val.slice(0, 500) });
    });
  }
} catch (e) {}
const readStore = (store) => {
  const out = [];
  try {
    for (let i = 0; i < store.length && out.length < maxEntries; i++) {
      const k = store.key(i);
      if (k != null) out.push({ key: String(k).slice(0, 200), value: String(store.getItem(k) || '').slice(0, 500) });
    }
  } catch (e) {}
  return out;
};
return {
  origin: location.origin || '',
  url: location.href,
  cookies: cookies,
  local_storage: readStore(window.localStorage),
  session_storage: readStore(window.sessionStorage)
};
"####;

const SECURITY_AUDIT: &str = r####"
const metas = [];
try {
  document.querySelectorAll('meta[http-equiv]').forEach((m) => {
    metas.push({ http_equiv: String(m.getAttribute('http-equiv') || ''), content: String(m.getAttribute('content') || '').slice(0, 500) });
  });
} catch (e) {}
const mixed = [];
try {
  if (location.protocol === 'https:' && performance && performance.getEntriesByType) {
    performance.getEntriesByType('resource').forEach((r) => {
      if (mixed.length < 50 && typeof r.name === 'string' && r.name.indexOf('http://') === 0) {
        mixed.push({ url: r.name.slice(0, 300), type: r.initiatorType || '' });
      }
    });
  }
} catch (e) {}
return {
  origin: location.origin || '',
  url: location.href,
  protocol: location.protocol || '',
  is_secure_context: !!window.isSecureContext,
  referrer: document.referrer || '',
  has_non_httponly_cookies: !!(document.cookie && document.cookie.length > 0),
  meta_http_equiv: metas,
  mixed_content_resources: mixed
};
"####;

/// Builds the script for a tool body. `args` becomes `ARGS` as a JSON literal.
pub fn op_script(op: &str, args: &Value) -> String {
    let body = match op {
        "snapshot" => SNAPSHOT,
        "click" => CLICK,
        "type" => TYPE,
        "press_key" => PRESS_KEY,
        "scroll" => SCROLL,
        "hover" => HOVER,
        "select_option" => SELECT_OPTION,
        "fill_form" => FILL_FORM,
        "get_text" => GET_TEXT,
        "get_html" => GET_HTML,
        "console" => CONSOLE,
        "network" => NETWORK,
        "page_info" => PAGE_INFO,
        "storage_inspect" => STORAGE_INSPECT,
        "security_headers_audit" => SECURITY_AUDIT,
        "http_replay" => HTTP_REPLAY,
        "check" => CHECK,
        "ready" => READY,
        _ => "return { error: 'unknown_op', message: 'unknown script op' };",
    };
    let literal = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_owned());
    // `</script` cannot matter here (no HTML), but U+2028 and U+2029 are
    // escaped so the literal stays valid in older script parsers.
    let literal = literal.replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
    format!("(() => {{\n{PRELUDE}\nconst ARGS = {literal};\n{body}\n}})()")
}

/// Script that presses a key. `target` carries `ref` or `selector` and the
/// `approved` kinds; it may be `Null`.
pub fn press_key_script(key: &KeyPress, target: Option<&Value>) -> String {
    let mut args = match target {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    args.insert("key".into(), json!(key.key));
    args.insert("control".into(), json!(key.control));
    args.insert("shift".into(), json!(key.shift));
    args.insert("alt".into(), json!(key.alt));
    args.insert("meta".into(), json!(key.meta));
    op_script("press_key", &Value::Object(args))
}

/// Script that only focuses the target of a key press (for hosts that send
/// real key events afterwards).
pub fn focus_script(target: &Value) -> String {
    let mut args = match target {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    args.insert("key".into(), json!(""));
    args.insert("mode".into(), json!("focus"));
    op_script("press_key", &Value::Object(args))
}

/// Script that installs the prelude so console and network capture start
/// with the document. Hosts can run it at document start.
pub fn install_script() -> String {
    format!("(() => {{\n{PRELUDE}\nreturn true;\n}})()")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_a_json_literal_not_code() {
        let evil = "\"; alert(1); //";
        let script = op_script("click", &json!({"selector": evil}));
        assert!(script.contains(r#"const ARGS = {"selector":"\"; alert(1); //"};"#));
    }

    #[test]
    fn line_separators_are_escaped() {
        let script = op_script("click", &json!({"selector": "a\u{2028}b"}));
        assert!(script.contains("\\u2028"));
        assert!(!script.contains('\u{2028}'));
    }

    #[test]
    fn every_op_has_a_body() {
        for op in [
            "snapshot", "click", "type", "press_key", "scroll", "hover", "select_option", "fill_form",
            "get_text", "get_html", "console", "network", "page_info", "check", "ready",
        ] {
            assert!(!op_script(op, &json!({})).contains("unknown_op"), "{op}");
        }
        assert!(op_script("nope", &json!({})).contains("unknown_op"));
    }

    #[test]
    fn scripts_are_balanced() {
        for op in ["snapshot", "click", "type", "press_key", "fill_form", "get_html", "network"] {
            let script = op_script(op, &json!({}));
            let open = script.matches('{').count();
            let close = script.matches('}').count();
            // Braces inside string and regex literals are rare enough that a
            // mismatch of more than a few signals a broken edit.
            assert!((open as i64 - close as i64).abs() <= 4, "{op}: {open} vs {close}");
        }
    }

    #[test]
    fn key_press_script_carries_modifiers_and_target() {
        let key = KeyPress { key: "a".into(), control: true, shift: false, alt: false, meta: false };
        let script = press_key_script(&key, Some(&json!({"ref": "e4", "approved": ["form_submit"]})));
        assert!(script.contains("\"ref\":\"e4\""));
        assert!(script.contains("\"control\":true"));
        assert!(script.contains("\"approved\":[\"form_submit\"]"));
    }

    #[test]
    fn secrets_are_never_printed_in_the_page_tree_script() {
        // The tree prints a placeholder for password and card fields.
        assert!(PRELUDE.contains("[hidden, "));
        assert!(GET_HTML.contains("A.hidden(n)"));
    }
}
