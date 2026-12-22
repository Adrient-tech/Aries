// Aries Web Animations (Web Animations Level 1 and 2, CSS Animations 2, Scroll-driven Animations).
//
// Copyright (c) Adrient. Written for Aries; the model follows the W3C specs.
//
// This file is the body of `function (natives, global) { ... }`. Parts 00..99 are joined by
// `mod.rs` in file-name order. `natives` carries the few things JavaScript cannot do:
//   cssSnapshots(elementOrDocument) -> [{...}]   live CSS animation / transition state
//   cssControl(element, kind, name, op, arg)    pause / play / cancel / finish / seek on it
//   cssDrive(element, name, totalProgress)       drive a CSS animation from a progress timeline
(function (natives, global) {
"use strict";

const NativeEventTarget = global.EventTarget;
const NativePlaybackEvent = global.AnimationPlaybackEvent;
const NativeDOMException = global.DOMException;
const perfNow = natives.now || (() => global.performance.now());
const rafNative = natives.raf || ((cb) => global.requestAnimationFrame(cb));
const getComputed = (el, pseudo) => global.getComputedStyle(el, pseudo || null);
const INF = Infinity;
const isFiniteNumber = (v) => typeof v === "number" && Number.isFinite(v);

function domError(name, message) {
    return new NativeDOMException(message, name);
}
function typeErr(message) {
    return new TypeError(message);
}
function clamp01(v) {
    return v < 0 ? 0 : v > 1 ? 1 : v;
}
function lerp(a, b, t) {
    return a + (b - a) * t;
}
function trimNum(n) {
    if (!Number.isFinite(n)) return String(n);
    const s = (+n.toFixed(6)).toString();
    return s === "-0" ? "0" : s;
}
function camelToKebab(name) {
    if (name === "cssFloat") return "float";
    if (name === "cssOffset") return "offset";
    if (name.startsWith("--")) return name;
    if (/^webkit[A-Z]/.test(name)) name = "-" + name;
    return name.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase());
}
function kebabToCamel(name) {
    if (name === "float") return "cssFloat";
    if (name.startsWith("--")) return name;
    return name.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
}
// Split on top-level separators, ignoring those inside () or quotes.
function splitTop(text, sep) {
    const out = [];
    let depth = 0, cur = "", quote = null;
    for (let i = 0; i < text.length; i++) {
        const ch = text[i];
        if (quote) {
            cur += ch;
            if (ch === quote) quote = null;
            continue;
        }
        if (ch === '"' || ch === "'") { quote = ch; cur += ch; continue; }
        if (ch === "(") depth++;
        else if (ch === ")") depth = Math.max(0, depth - 1);
        const isSep = depth === 0 && (sep === " " ? /\s/.test(ch) : ch === sep);
        if (isSep) {
            if (sep !== " " || cur !== "") out.push(cur);
            cur = "";
        } else cur += ch;
    }
    if (sep !== " " || cur !== "") out.push(cur);
    return out.map((s) => s.trim());
}
