//! Sanitizer API: `Sanitizer`, `Element.setHTML()`, `ShadowRoot.setHTML()`,
//! `Document.parseHTML()`.
//!
//! HTML is parsed into an inert `<template>` (no scripts run, no images load),
//! then walked. Always removed, whatever the configuration: script-capable and
//! embedding elements (`script`, `iframe`, `object`, `embed`, `frame`, `base`,
//! `meta`, `link`, `style`, SVG `script`/`foreignObject`/animation elements),
//! every `on*` attribute, `srcdoc`, and URL attributes that use `javascript:`,
//! `vbscript:` or `data:text/html`. A configuration can only narrow that.
//! Parsing uses the template as context, so `setHTML` on a `<table>`/`<tr>`
//! parent does not get table-aware parsing. Trusted Types do not apply to
//! `setHTML`, as the spec says; if a page's policy blocks the parse sink, an
//! internal pass-through policy (`aries-sanitizer`) is created.

pub(super) const JS: &str = r####"
if (typeof global.Sanitizer === 'function' || !global.Element || !global.Element.prototype.setHTMLUnsafe) return;
const doc = global.document;
const CLEAN = Symbol('clean');

const ALWAYS_REMOVE = new Set(['script', 'iframe', 'frame', 'frameset', 'object', 'embed', 'applet', 'base', 'meta', 'link', 'style',
  'noscript', 'foreignobject', 'animate', 'set', 'animatemotion', 'animatetransform', 'handler', 'listener']);
const URL_ATTRIBUTES = new Set(['href', 'src', 'action', 'formaction', 'xlink:href', 'poster', 'background', 'data', 'cite', 'ping',
  'codebase', 'manifest', 'longdesc', 'srcset']);

function nameOf(entry) {
  if (typeof entry === 'string') return entry.toLowerCase();
  if (entry && typeof entry === 'object' && typeof entry.name === 'string') return entry.name.toLowerCase();
  throw new TypeError('Invalid sanitizer name.');
}
function nameSet(list) { return list === undefined ? undefined : new Set([...list].map(nameOf)); }

class Sanitizer {
  #config;
  constructor(configuration) {
    if (configuration === 'default' || configuration === undefined) configuration = {};
    if (configuration === null || typeof configuration !== 'object') throw new TypeError('Invalid sanitizer configuration.');
    if (configuration.elements !== undefined && configuration.removeElements !== undefined) throw new TypeError('"elements" and "removeElements" cannot both be given.');
    if (configuration.attributes !== undefined && configuration.removeAttributes !== undefined) throw new TypeError('"attributes" and "removeAttributes" cannot both be given.');
    this.#config = {
      elements: nameSet(configuration.elements), removeElements: nameSet(configuration.removeElements) || new Set(),
      replaceWithChildrenElements: nameSet(configuration.replaceWithChildrenElements) || new Set(),
      attributes: nameSet(configuration.attributes), removeAttributes: nameSet(configuration.removeAttributes) || new Set(),
      comments: !!configuration.comments, dataAttributes: configuration.dataAttributes !== false,
    };
  }
  get() {
    const c = this.#config, list = (set) => [...set].map((name) => ({ name, namespace: null }));
    const out = { removeElements: list(c.removeElements), replaceWithChildrenElements: list(c.replaceWithChildrenElements),
      removeAttributes: list(c.removeAttributes), comments: c.comments, dataAttributes: c.dataAttributes };
    if (c.elements) { out.elements = list(c.elements); delete out.removeElements; }
    if (c.attributes) { out.attributes = list(c.attributes); delete out.removeAttributes; }
    return out;
  }
  allowElement(element) {
    const c = this.#config, name = nameOf(element);
    c.removeElements.delete(name); c.replaceWithChildrenElements.delete(name);
    if (c.elements) c.elements.add(name);
  }
  removeElement(element) {
    const c = this.#config, name = nameOf(element);
    c.replaceWithChildrenElements.delete(name); c.removeElements.add(name);
    if (c.elements) c.elements.delete(name);
  }
  replaceElementWithChildren(element) {
    const c = this.#config, name = nameOf(element);
    c.removeElements.delete(name); c.replaceWithChildrenElements.add(name);
    if (c.elements) c.elements.delete(name);
  }
  allowAttribute(attribute) {
    const c = this.#config, name = nameOf(attribute);
    c.removeAttributes.delete(name);
    if (c.attributes) c.attributes.add(name);
  }
  removeAttribute(attribute) {
    const c = this.#config, name = nameOf(attribute);
    c.removeAttributes.add(name);
    if (c.attributes) c.attributes.delete(name);
  }
  setComments(allow) { this.#config.comments = !!allow; }
  setDataAttributes(allow) { this.#config.dataAttributes = !!allow; }
  // The unsafe names are removed by every sanitizer already.
  removeUnsafe() {}
  sanitize(input) {
    const source = input && input.nodeType === 9 ? input.body || input.documentElement : input;
    if (!source || (source.nodeType !== 11 && source.nodeType !== 1)) throw new TypeError('sanitize() needs a Document or DocumentFragment.');
    // Work on a copy made in the input's own document, so nothing is fetched or run.
    const fragment = (source.ownerDocument || doc).createDocumentFragment();
    for (const child of [...source.childNodes]) fragment.appendChild(child.cloneNode(true));
    clean(fragment, this.#config);
    return fragment;
  }
  [CLEAN](fragment) { clean(fragment, this.#config); return fragment; }
}
tagged(Sanitizer, 'Sanitizer');

function unsafeUrl(value) {
  const compact = value.replace(/[\u0000-\u0020\u007f]+/g, '').toLowerCase();
  return compact.startsWith('javascript:') || compact.startsWith('vbscript:') || compact.startsWith('data:text/html') || compact.startsWith('data:application/xhtml');
}
function cleanAttributes(element, config) {
  for (const attribute of [...element.attributes]) {
    const name = attribute.name.toLowerCase();
    let remove = name.startsWith('on') || name === 'srcdoc' || config.removeAttributes.has(name);
    if (!remove && URL_ATTRIBUTES.has(name) && unsafeUrl(attribute.value)) remove = true;
    if (!remove) {
      if (name.startsWith('data-')) remove = !config.dataAttributes;
      else if (config.attributes) remove = !config.attributes.has(name);
    }
    if (remove) element.removeAttribute(attribute.name);
  }
}
function clean(parent, config) {
  for (const node of [...parent.childNodes]) {
    if (node.nodeType === 8) { if (!config.comments) parent.removeChild(node); continue; }
    if (node.nodeType !== 1) continue;
    const name = node.localName.toLowerCase();
    if (ALWAYS_REMOVE.has(name) || config.removeElements.has(name) || (config.elements && !config.elements.has(name) && !config.replaceWithChildrenElements.has(name))) {
      parent.removeChild(node);
      continue;
    }
    if (node.content) clean(node.content, config);
    clean(node, config);
    cleanAttributes(node, config);
    if (config.replaceWithChildrenElements.has(name)) {
      while (node.firstChild) parent.insertBefore(node.firstChild, node);
      parent.removeChild(node);
    }
  }
}

let ttPolicy;
function parseInert(html) {
  const template = doc.createElement('template');
  try {
    template.innerHTML = html;
  } catch (error) {
    if (ttPolicy === undefined) {
      try { ttPolicy = global.trustedTypes ? global.trustedTypes.createPolicy('aries-sanitizer', { createHTML: (s) => s }) : null; } catch (e) { ttPolicy = null; }
    }
    if (!ttPolicy) throw error;
    template.innerHTML = ttPolicy.createHTML(html);
  }
  return template.content;
}
function sanitizerFrom(options) {
  const given = options && options.sanitizer;
  if (given === undefined || given === 'default') return new Sanitizer();
  return given instanceof Sanitizer ? given : new Sanitizer(given);
}
function setHTML(html, options) {
  // The parsed fragment is inert and ours alone, so it is cleaned in place and only then adopted.
  this.replaceChildren(sanitizerFrom(options)[CLEAN](parseInert(String(html))));
}
defMethod(global.Element.prototype, 'setHTML', function setHTMLSafe(html, options) {
  if (this.localName === 'script') throw new DOMEx('setHTML is not allowed on a script element.', 'NotSupportedError');
  return setHTML.call(this, html, options);
});
if (global.ShadowRoot) defMethod(global.ShadowRoot.prototype, 'setHTML', function setHTMLSafe(html, options) { return setHTML.call(this, html, options); });
if (global.Document) {
  defMethod(global.Document, 'parseHTML', function parseHTML(html, options) {
    const result = doc.implementation.createHTMLDocument('');
    result.body.replaceChildren(sanitizerFrom(options)[CLEAN](parseInert(String(html))));
    return result;
  });
}
exposeGlobal('Sanitizer', Sanitizer);
"####;
