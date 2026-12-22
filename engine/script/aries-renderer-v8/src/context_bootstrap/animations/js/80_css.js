// ---- CSSAnimation / CSSTransition: live views of the style engine's animations ----
//
// The style engine runs CSS animations and transitions. These objects mirror that state so
// getAnimations() reports them with real timing, and play()/pause()/cancel()/finish()/
// currentTime control the engine's animation through `natives.cssControl`.

const CSS_TOKEN = Symbol("css-animation");
const cssObjects = new WeakMap(); // element -> Map(key -> CSSAnimation | CSSTransition)

function cssUnsupported(what) {
    throw domError("NotSupportedError", what + " is controlled by style for CSS animations and transitions.");
}

function cssTimingFromSnapshot(snap) {
    const timing = defaultTiming();
    timing.delay = snap.delayMs;
    timing.duration = snap.durationMs;
    timing.iterations = snap.iterations;
    timing.direction = DIRECTIONS.includes(snap.direction) ? snap.direction : "normal";
    timing.fill = FILL_MODES.includes(snap.fill) ? snap.fill : "none";
    return timing;
}

function snapshotKey(snap) {
    return snap.kind + "|" + snap.name;
}

// Finds the @keyframes rule for `name` that applies to `element` (last one wins).
function findKeyframesRule(element, name) {
    let found = null;
    const scan = (sheets) => {
        for (const sheet of sheets) {
            let rules;
            try { rules = sheet.cssRules; } catch (_) { continue; }
            for (const rule of Array.from(rules || [])) {
                if (typeof global.CSSKeyframesRule === "function" && rule instanceof global.CSSKeyframesRule) {
                    if (rule.name === name) found = rule;
                } else if (rule.cssRules && rule.type !== 7) {
                    scan([rule]); // @media / @supports / @layer wrappers
                }
            }
        }
    };
    try {
        const root = element.getRootNode ? element.getRootNode() : null;
        if (root && root.styleSheets && root !== element.ownerDocument) scan(Array.from(root.styleSheets));
        scan(Array.from(element.ownerDocument.styleSheets));
    } catch (_) { /* inaccessible sheets */ }
    return found;
}

function keyframesFromRule(rule) {
    const frames = [];
    for (const kr of Array.from(rule.cssRules)) {
        const offsets = splitTop(String(kr.keyText), ",").map((t) => {
            const s = t.trim().toLowerCase();
            if (s === "from") return 0;
            if (s === "to") return 1;
            const m = /^([+-]?[\d.]+)%$/.exec(s);
            return m ? parseFloat(m[1]) / 100 : NaN;
        }).filter((o) => o >= 0 && o <= 1);
        const props = new Map();
        let easing = LINEAR_EASING, composite = "auto";
        const style = kr.style;
        for (let i = 0; i < style.length; i++) {
            const prop = style.item(i);
            const text = style.getPropertyValue(prop);
            if (prop === "animation-timing-function") easing = parseEasing(text) || LINEAR_EASING;
            else if (prop === "animation-composition") composite = COMPOSITES.includes(text) ? text : "auto";
            else if (!prop.startsWith("animation-")) props.set(prop, text);
        }
        for (const offset of offsets) frames.push({ offset, easing, composite, props: new Map(props) });
    }
    return frames.map((f, i) => [f, i]).sort((a, b) => a[0].offset - b[0].offset || a[1] - b[1]).map((p) => p[0]);
}

function cssFrames(snap) {
    if (snap.kind !== "animation") return [];
    const rule = findKeyframesRule(snap.element, snap.name);
    return rule ? keyframesFromRule(rule) : [];
}

function cssSnapshotsFor(root) {
    try {
        return natives.cssSnapshots(root) || [];
    } catch (_) {
        return [];
    }
}

function createCssObject(snap) {
    const Ctor = snap.kind === "animation" ? CSSAnimation : CSSTransition;
    return new Ctor(CSS_TOKEN, snap);
}

function cssAnimationsForSnapshots(snaps) {
    const out = [];
    let order = 0;
    for (const snap of snaps) {
        if (snap.state === "canceled") continue;
        let map = cssObjects.get(snap.element);
        if (!map) cssObjects.set(snap.element, (map = new Map()));
        const key = snapshotKey(snap);
        let obj = map.get(key);
        if (!obj) {
            obj = createCssObject(snap);
            map.set(key, obj);
        }
        const st = AN.get(obj);
        st.css.cssOrder = order++;
        st.css.syncedAt = -1;
        st.css.snap = snap;
        cssSync(obj, st, snap);
        out.push(obj);
    }
    return out;
}

function cssSync(animation, st, givenSnap) {
    const c = st.css;
    c.syncedAt = frameSerial;
    let snap = givenSnap;
    if (!snap) {
        snap = cssSnapshotsFor(c.element).find((s) => snapshotKey(s) === c.key) || null;
    }
    if (!snap || snap.state === "canceled") {
        c.active = false;
        if (!c.ended) {
            c.ended = true;
            if (playStateOf(st) !== "idle") queueEvent(animation, st, "cancel");
            st.holdTime = null;
            st.startTime = null;
            st.pending = null;
            live.delete(animation);
            const map = cssObjects.get(c.element);
            if (map) map.delete(c.key);
        }
        return;
    }
    c.ended = false;
    c.snap = snap;
    const fx = FX.get(st.effect);
    fx.timing = cssTimingFromSnapshot(snap);
    const now = documentNow();
    if (snap.state === "paused") {
        st.holdTime = snap.currentMs;
        st.startTime = null;
    } else {
        st.holdTime = null;
        st.startTime = now - snap.currentMs;
    }
    st.pending = null;
    c.active = snap.state === "running" || snap.state === "pending";
    live.add(animation);
    if (st.finished.settled === false && playStateOf(st) === "finished") {
        st.finished.settled = true;
        st.finished.resolveFn(animation);
    }
}

function cssControl(animation, st, op, arg) {
    const c = st.css;
    let ok = false;
    try {
        ok = !!natives.cssControl(c.element, c.kind, c.name, op, arg === undefined ? 0 : arg);
    } catch (_) { ok = false; }
    if (!ok && op !== "cancel") throw domError("InvalidStateError", "The CSS animation is no longer active.");
    c.syncedAt = -1;
    cssSync(animation, st);
    requestTick();
}

class CSSAnimation extends Animation {
    constructor(token, snap) {
        if (token !== CSS_TOKEN) throw typeErr("Illegal constructor");
        super(null, documentTimeline(snap.element.ownerDocument));
        const st = AN.get(this);
        const effect = makeCssEffect(snap.element, null, cssTimingFromSnapshot(snap), cssFrames(snap));
        setAnimationEffect(this, st, effect);
        st.css = { kind: "animation", element: snap.element, name: snap.name, key: snapshotKey(snap), syncedAt: -1, active: false, ended: false, cssOrder: 0, snap };
    }
    get animationName() { return AN.get(this).css.name; }
}

class CSSTransition extends Animation {
    constructor(token, snap) {
        if (token !== CSS_TOKEN) throw typeErr("Illegal constructor");
        super(null, documentTimeline(snap.element.ownerDocument));
        const st = AN.get(this);
        // The engine does not expose the start/end values of a running transition, so the
        // effect has timing but no keyframes.
        const effect = makeCssEffect(snap.element, null, cssTimingFromSnapshot(snap), []);
        setAnimationEffect(this, st, effect);
        st.css = { kind: "transition", element: snap.element, name: snap.name, key: snapshotKey(snap), syncedAt: -1, active: false, ended: false, cssOrder: 0, snap };
    }
    get transitionProperty() { return AN.get(this).css.name; }
}

// ---- scroll-driven CSS animations (animation-timeline / animation-range) ----

let cssScrollWatch = false; // a CSS animation may be bound to a scroll or view timeline
const cssTimelineCache = new WeakMap(); // element -> Map(text -> timeline)

function hasProgressAnimations() {
    for (const a of live) {
        if (progressBased(AN.get(a))) return true;
    }
    return false;
}

function cssList(cs, prop) {
    const text = cs.getPropertyValue(prop);
    return text ? splitTop(text, ",") : [];
}
function pick(list, index, fallback) {
    if (list.length === 0) return fallback;
    return list[index % list.length];
}

function nearestScrollerFor(el, axis) {
    return nearestScroller(el, isVerticalAxis(el, axis));
}

function findNamedTimeline(el, ident) {
    for (let node = el; node; node = node.parentElement) {
        let cs;
        try { cs = getComputed(node); } catch (_) { continue; }
        const scrollNames = splitTop(cs.getPropertyValue("scroll-timeline-name"), ",");
        const si = scrollNames.indexOf(ident);
        if (si >= 0) {
            const axis = pick(splitTop(cs.getPropertyValue("scroll-timeline-axis"), ","), si, "block");
            return { key: "s:" + ident, make: () => new ScrollTimeline({ source: node, axis: readAxisSafe(axis) }), owner: node };
        }
        const viewNames = splitTop(cs.getPropertyValue("view-timeline-name"), ",");
        const vi = viewNames.indexOf(ident);
        if (vi >= 0) {
            const axis = pick(splitTop(cs.getPropertyValue("view-timeline-axis"), ","), vi, "block");
            const inset = pick(splitTop(cs.getPropertyValue("view-timeline-inset"), ","), vi, "auto");
            return { key: "v:" + ident, make: () => new ViewTimeline({ subject: node, axis: readAxisSafe(axis), inset }), owner: node };
        }
    }
    return null;
}
function readAxisSafe(axis) {
    return ["block", "inline", "x", "y"].includes(axis) ? axis : "block";
}

function resolveCssTimeline(el, text) {
    text = text.trim();
    if (text === "" || text === "auto" || text === "none") return null;
    let map = cssTimelineCache.get(el);
    if (!map) cssTimelineCache.set(el, (map = new Map()));
    let m = /^scroll\((.*)\)$/i.exec(text);
    if (m) {
        let scroller = "nearest", axis = "block";
        for (const tok of splitTop(m[1], " ")) {
            if (["root", "nearest", "self"].includes(tok)) scroller = tok;
            else if (["block", "inline", "x", "y"].includes(tok)) axis = tok;
        }
        const cacheKey = "scroll:" + scroller + ":" + axis;
        if (map.has(cacheKey)) return map.get(cacheKey);
        const source = scroller === "root" ? scrollingRoot() : scroller === "self" ? el : nearestScrollerFor(el, axis);
        const tl = new ScrollTimeline({ source, axis });
        map.set(cacheKey, tl);
        return tl;
    }
    m = /^view\((.*)\)$/i.exec(text);
    if (m) {
        const toks = splitTop(m[1], " ");
        let axis = "block";
        const insetToks = [];
        for (const tok of toks) {
            if (["block", "inline", "x", "y"].includes(tok)) axis = tok; else insetToks.push(tok);
        }
        const cacheKey = "view:" + axis + ":" + insetToks.join(" ");
        if (map.has(cacheKey)) return map.get(cacheKey);
        const tl = new ViewTimeline({ subject: el, axis, inset: insetToks.length ? insetToks.join(" ") : undefined });
        map.set(cacheKey, tl);
        return tl;
    }
    const named = findNamedTimeline(el, text);
    if (!named) return null;
    const cacheKey = "named:" + named.key;
    const ownerMap = cssTimelineCache.get(named.owner) || new Map();
    cssTimelineCache.set(named.owner, ownerMap);
    if (!ownerMap.has(cacheKey)) ownerMap.set(cacheKey, named.make());
    return ownerMap.get(cacheKey);
}

// Binds CSS animations whose `animation-timeline` is a scroll/view timeline to scroll progress.
function driveCssScrollTimelines() {
    if (!cssScrollWatch) return;
    const snaps = cssSnapshotsFor(global.document).filter((s) => s.kind === "animation" && s.state !== "canceled");
    let any = false;
    for (const snap of snaps) {
        const el = snap.element;
        let cs;
        try { cs = getComputed(el); } catch (_) { continue; }
        const names = splitTop(cs.getPropertyValue("animation-name"), ",");
        const index = Math.max(0, names.indexOf(snap.name));
        const timelineText = pick(cssList(cs, "animation-timeline"), index, "auto");
        const tl = resolveCssTimeline(el, timelineText);
        if (!tl) continue;
        any = true;
        const range = {
            start: parseRangeValue(pick(cssList(cs, "animation-range-start"), index, "normal"), false),
            end: parseRangeValue(pick(cssList(cs, "animation-range-end"), index, "normal"), true),
        };
        const p = timelineProgressForRange(tl, range);
        if (p === null) continue;
        const iterations = Number.isFinite(snap.iterations) ? snap.iterations : 1;
        try { natives.cssDrive(el, snap.name, clamp01(p) * iterations); } catch (_) { /* element went away */ }
    }
    void any;
}

function installCssTriggers() {
    const wake = () => {
        cssScrollWatch = true;
        requestTick();
    };
    const doc = global.document;
    if (!doc) return;
    doc.addEventListener("animationstart", wake, { capture: true, passive: true });
    doc.addEventListener("animationiteration", wake, { capture: true, passive: true });
    const onGeometry = () => { if (cssScrollWatch || hasProgressAnimations()) requestTick(); };
    global.addEventListener("scroll", onGeometry, { capture: true, passive: true });
    global.addEventListener("resize", onGeometry, { passive: true });
}
