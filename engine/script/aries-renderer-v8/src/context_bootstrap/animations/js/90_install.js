// ---- Public surface: Element.animate, getAnimations, document.timeline, globals ----

function isRelevant(a) {
    const st = AN.get(a);
    if (!st || st.replaceState === "removed") return false;
    const fx = effectOf(st);
    if (!fx) return false;
    return effectIsCurrent(fx) || effectIsInEffect(fx);
}

// Composite order: CSS transitions, then CSS animations, then script animations.
function orderKey(a) {
    const st = AN.get(a);
    if (st.css) return [st.css.kind === "transition" ? 0 : 1, st.css.cssOrder, st.seq];
    return [2, 0, st.seq];
}
function compareAnimations(x, y) {
    const a = orderKey(x), b = orderKey(y);
    return a[0] - b[0] || a[1] - b[1] || a[2] - b[2];
}

function scriptAnimationsFor(predicate) {
    const out = [];
    for (const a of live) {
        const st = AN.get(a);
        if (st.css) continue;
        const fx = effectOf(st);
        if (fx && fx.target && predicate(fx) && isRelevant(a)) out.push(a);
    }
    return out;
}

function getAnimationsForElement(el, options) {
    const subtree = !!(options && options.subtree);
    const inScope = (target) => target === el || (subtree && el.contains(target));
    const out = scriptAnimationsFor((fx) => inScope(fx.target) && (subtree || !fx.pseudo));
    const snaps = cssSnapshotsFor(subtree ? el.ownerDocument : el).filter((s) => inScope(s.element));
    for (const a of cssAnimationsForSnapshots(snaps)) {
        if (isRelevant(a)) out.push(a);
    }
    return out.sort(compareAnimations);
}

function getAnimationsForDocument(doc) {
    const out = scriptAnimationsFor((fx) => fx.target.isConnected && fx.target.ownerDocument === doc);
    for (const a of cssAnimationsForSnapshots(cssSnapshotsFor(doc))) {
        if (isRelevant(a)) out.push(a);
    }
    return out.sort(compareAnimations);
}

function elementAnimate(keyframes, options) {
    if (!(this instanceof global.Element)) throw typeErr("Illegal invocation");
    const effect = new KeyframeEffect(this, keyframes, options);
    let timeline;
    if (options !== null && typeof options === "object" && options.timeline !== undefined) timeline = options.timeline;
    else timeline = documentTimeline(this.ownerDocument);
    const animation = new Animation(effect, timeline);
    if (options !== null && typeof options === "object") {
        if (options.id !== undefined) animation.id = String(options.id);
        if (options.rangeStart !== undefined) animation.rangeStart = options.rangeStart;
        if (options.rangeEnd !== undefined) animation.rangeEnd = options.rangeEnd;
    }
    animation.play();
    return animation;
}

function elementGetAnimations(options) {
    if (!(this instanceof global.Element)) throw typeErr("Illegal invocation");
    return getAnimationsForElement(this, options);
}

function documentGetAnimations() {
    return getAnimationsForDocument(this);
}

function shadowRootGetAnimations() {
    const root = this;
    const out = scriptAnimationsFor((fx) => fx.target.isConnected && fx.target.getRootNode() === root);
    return out.sort(compareAnimations);
}

// WebIDL shape: operations and attributes are enumerable, interface objects are non-enumerable
// writable configurable globals, and prototypes carry a toStringTag.
function webidlify(ctor, name) {
    for (const key of Reflect.ownKeys(ctor.prototype)) {
        if (key === "constructor") continue;
        const desc = Object.getOwnPropertyDescriptor(ctor.prototype, key);
        if (desc.enumerable) continue;
        Object.defineProperty(ctor.prototype, key, Object.assign({}, desc, { enumerable: true }));
    }
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: name, configurable: true });
    Object.defineProperty(global, name, { value: ctor, writable: true, configurable: true, enumerable: false });
}

const INTERFACES = [
    ["AnimationTimeline", AnimationTimeline], ["DocumentTimeline", DocumentTimeline],
    ["ScrollTimeline", ScrollTimeline], ["ViewTimeline", ViewTimeline],
    ["AnimationEffect", AnimationEffect], ["KeyframeEffect", KeyframeEffect],
    ["Animation", Animation], ["CSSAnimation", CSSAnimation], ["CSSTransition", CSSTransition],
];

function defineMethod(target, name, fn, length) {
    Object.defineProperty(fn, "name", { value: name, configurable: true });
    Object.defineProperty(fn, "length", { value: length, configurable: true });
    Object.defineProperty(target, name, { value: fn, writable: true, configurable: true, enumerable: true });
}

for (const [name, ctor] of INTERFACES) webidlify(ctor, name);

if (global.Element) {
    defineMethod(global.Element.prototype, "animate", elementAnimate, 1);
    defineMethod(global.Element.prototype, "getAnimations", elementGetAnimations, 0);
}
if (global.Document) {
    defineMethod(global.Document.prototype, "getAnimations", documentGetAnimations, 0);
    Object.defineProperty(global.Document.prototype, "timeline", {
        get() { return documentTimeline(this); },
        enumerable: true, configurable: true,
    });
}
if (global.ShadowRoot) defineMethod(global.ShadowRoot.prototype, "getAnimations", shadowRootGetAnimations, 0);

installCssTriggers();

// Script animations of `transform` and `opacity` the compositor can run while this thread is
// busy: time-based, replace-composite, on an element. Each comes back sampled over one
// iteration in normal direction with the effect easing applied; the compositor applies the
// delay, direction, iterations and fill. Transform samples are 2D matrices of the transform
// function list (px lengths only); other units stay on this thread.
const COMPOSITOR_SAMPLE_STEPS = 60;
// Lengths of a transform function resolved against the box (%, em, rem, vw, vh, px).
function resolvedLength(a, ctx, basis) {
    if (a.t === "num") return a.v;
    let total = 0;
    for (const [unit, value] of Object.entries(a.u || {})) {
        if (!value) continue;
        switch (unit) {
            case "px": total += value; break;
            case "%": total += (value / 100) * basis; break;
            case "em": total += value * ctx.em; break;
            case "rem": total += value * ctx.rem; break;
            case "vw": total += (value / 100) * ctx.vw; break;
            case "vh": total += (value / 100) * ctx.vh; break;
            default: return null;
        }
    }
    return total;
}
function resolvedTransformMatrix(fns, ctx) {
    let m = [1, 0, 0, 1, 0, 0];
    for (const f of fns) {
        let fm;
        if (f.n === "translate") {
            const x = resolvedLength(f.args[0], ctx, ctx.w), y = resolvedLength(f.args[1], ctx, ctx.h);
            if (x === null || y === null) return null;
            fm = [1, 0, 0, 1, x, y];
        } else {
            fm = fnToMatrix(f);
        }
        if (!fm) return null;
        m = mulMatrix(m, fm);
    }
    return m;
}
function compositorSamples() {
    const out = [];
    // Several effects on one element property go over as one stack in composite order. The
    // stack is only sent whole: when any of its effects cannot run on the compositor (a CSS
    // animation, a finished or unsampled effect), the property stays on this thread.
    const users = new Map();
    const bad = new Map();
    const markBad = (target, props) => {
        let set = bad.get(target);
        if (!set) bad.set(target, (set = new Set()));
        for (const p of props) set.add(p);
    };
    const isBad = (target, prop) => !!(bad.get(target) && bad.get(target).has(prop));
    for (const a of live) {
        const st = AN.get(a);
        const fx = st && effectOf(st);
        if (!fx || !fx.target || !fx.propFrames) continue;
        for (const prop of fx.propFrames.keys()) {
            const key = prop;
            let byElement = users.get(fx.target);
            if (!byElement) users.set(fx.target, (byElement = new Map()));
            byElement.set(key, (byElement.get(key) || 0) + 1);
        }
    }
    for (const a of live) {
        const st = AN.get(a);
        if (!st || st.replaceState === "removed") continue;
        const progress = progressBased(st);
        const fx = effectOf(st);
        const stackProps = fx && fx.target && fx.propFrames
            ? ["transform", "opacity"].filter((p) => fx.propFrames.has(p)) : [];
        // Time-based CSS animations run from the style engine; scroll-driven
        // ones (animation-timeline) are driven from here.
        if (st.css && !progress) { if (stackProps.length) markBad(fx.target, stackProps); continue; }
        if (!fx || !fx.target || fx.pseudo || !fx.target.isConnected || !fx.propFrames) {
            if (stackProps.length) markBad(fx.target, stackProps);
            continue;
        }
        const timing = fx.timing;
        const duration = timing.duration === "auto" ? (progress ? 100 : 0) : timing.duration;
        let timeline = null;
        if (progress) {
            const s = TL.get(st.timeline);
            const pos = s && s.positions({ start: st.rangeStart, end: st.rangeEnd });
            if (!pos) { markBad(fx.target, stackProps); continue; }
            const vertical = s.kind === "view" ? isVerticalAxis(s.subject, s.axis) : isVerticalAxis(s.source, s.axis);
            let scroller = s.kind === "view" ? nearestScroller(s.subject, vertical) : s.source;
            const root = scroller === global.document.documentElement || scroller === global.document.body || scroller === scrollingRoot();
            timeline = { scroller: root ? null : scroller, vertical, start: pos[0], end: pos[1], scale: progressScale(st) };
        }
        let ctx;
        try {
            const cs = getComputed(fx.target);
            ctx = {
                w: fx.target.offsetWidth || 0, h: fx.target.offsetHeight || 0,
                em: parseFloat(cs.fontSize) || 16,
                rem: parseFloat(getComputed(global.document.documentElement).fontSize) || 16,
                vw: global.innerWidth || 0, vh: global.innerHeight || 0,
            };
        } catch (_) { markBad(fx.target, stackProps); continue; }
        if (!(duration > 0) || !Number.isFinite(duration)) { markBad(fx.target, stackProps); continue; }
        const state = playStateOf(st);
        if (state !== "running" && state !== "paused") { markBad(fx.target, stackProps); continue; }
        const current = currentTimeOf(st);
        if (current === null) { markBad(fx.target, stackProps); continue; }
        const sampleTiming = Object.assign({}, timing, {
            delay: 0, endDelay: 0, iterations: 1, iterationStart: 0, direction: "normal", fill: "both",
        });
        for (const prop of ["transform", "opacity"]) {
            const list = fx.propFrames.get(prop);
            if (!list) continue;
            const stacked = (users.get(fx.target).get(prop) || 0) > 1;
            const relative = stacked && fx.composite !== "replace";
            // add / accumulate compose with the value underneath this animation. In a stack
            // the compositor composes with the effects below, so the sample is relative to
            // the neutral value (identity transform, zero opacity).
            const entry = applied.get(fx.target) && applied.get(fx.target).get(prop);
            const base = relative
                ? (prop === "opacity" ? { t: "num", v: 0 } : { t: "transform", fns: [] })
                : underlyingValue(fx.target, prop, entry || null);
            const samples = [];
            let usable = true;
            for (let step = 0; step <= COMPOSITOR_SAMPLE_STEPS && usable; step++) {
                const at = step / COMPOSITOR_SAMPLE_STEPS;
                const c = computeTiming(sampleTiming, at * duration, false, 0);
                if (c.progress === null) { usable = false; break; }
                const iteration = fx.iterationComposite === "accumulate" ? (effectComputed(fx).currentIteration || 0) : 0;
                const value = sampleProperty(list, prop, c.progress, iteration, fx.composite, fx.iterationComposite,
                    () => base);
                if (prop === "opacity") {
                    const v = value && value.t === "num" ? value.v : Number(serializeValue(value, prop));
                    if (!Number.isFinite(v)) usable = false; else samples.push([at, v]);
                } else {
                    const m = value && value.t === "transform" ? resolvedTransformMatrix(value.fns, ctx) : null;
                    if (!m || !m.every(Number.isFinite)) usable = false; else samples.push([at, m]);
                }
            }
            if (!usable || samples.length < 2) { markBad(fx.target, [prop]); continue; }
            // Time-based: seconds. Scroll-driven: the timeline's own units.
            const unit = progress ? 1 : 1000;
            // Accumulating iterations differ: only the current one is handed over.
            const accumulate = fx.iterationComposite === "accumulate";
            out.push({
                target: fx.target, seq: st.seq, property: prop, samples, timeline,
                duration: duration / unit, delay: timing.delay / unit, endDelay: timing.endDelay / unit,
                iterations: accumulate ? 1 : timing.iterations, iterationStart: accumulate ? 0 : timing.iterationStart,
                direction: DIRECTIONS.indexOf(timing.direction),
                fill: Math.max(0, FILL_MODES.indexOf(timing.fill === "auto" ? "none" : timing.fill)),
                rate: st.rate, currentTime: accumulate ? (current % duration) / unit : current / unit, paused: state === "paused",
                composite: relative ? (fx.composite === "add" ? 1 : 2) : 0, order: 0, animation: a,
            });
        }
    }
    // Drop stacks with an effect that stays on this thread, and number the rest in composite order.
    const kept = out.filter((entry) => !isBad(entry.target, entry.property));
    kept.sort((x, y) => compareAnimations(x.animation, y.animation));
    const rank = new Map();
    for (const entry of kept) {
        let byProp = rank.get(entry.target);
        if (!byProp) rank.set(entry.target, (byProp = new Map()));
        const n = byProp.get(entry.property) || 0;
        entry.order = n;
        byProp.set(entry.property, n + 1);
        delete entry.animation;
    }
    return kept;
}

const api = {
    animate: elementAnimate,
    getAnimations: elementGetAnimations,
    documentGetAnimations,
    Animation,
    KeyframeEffect,
    compositorSamples,
};
if (natives.exposeInternals) {
    api.internals = {
        parseEasing, parseValue, serializeValue, interpolateValues, addValues, normalizeTiming, computeTiming,
        processKeyframes, computeKeyframeOffsets, buildPropertyFrames, sampleProperty, decompose2d, recompose2d,
        parseRangeValue, viewRange, resolveRange, timelineIsProgress, frame, getAnimationsForDocument,
    };
}
return api;
})
