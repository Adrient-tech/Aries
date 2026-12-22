// ---- Animation (Web Animations 1, section 5; playback model) ----

const AN = new WeakMap(); // animation -> internal state
const live = new Set(); // animations that are not idle (candidates for relevance and ticking)
const pendingEvents = []; // animation events dispatched at the next frame
let animationSerial = 0; // creation order = composite order for script animations
let frameSerial = 0;
let tickHandle = null;
let applyDirty = false;
const noop = () => {};

function deferred() {
    const d = { settled: false };
    d.promise = new Promise((resolve, reject) => { d.resolveFn = resolve; d.rejectFn = reject; });
    d.promise.catch(noop); // rejections (cancel) are expected; never report them as unhandled
    return d;
}
function resolvedDeferred(value) {
    const d = deferred();
    d.settled = true;
    d.resolveFn(value);
    return d;
}

function AS(animation) {
    const state = AN.get(animation);
    if (!state) throw typeErr("Illegal invocation");
    if (state.css && state.css.syncedAt !== frameSerial) cssSync(animation, state);
    return state;
}

function requestTick() {
    if (tickHandle !== null) return;
    tickHandle = rafNative((ts) => frame(ts));
}

// ---- derived values ----
function progressBased(st) {
    return timelineIsProgress(st.timeline);
}
function effectOf(st) {
    return st.effect ? FX.get(st.effect) : null;
}
function endOf(st) {
    const fx = effectOf(st);
    if (!fx) return 0;
    return endTimeOf(fx.timing, progressBased(st) ? 100 : 0);
}
function progressScale(st) {
    const end = endOf(st);
    return Number.isFinite(end) && end > 0 ? end : 100;
}
function tlTime(st) {
    const tl = st.timeline;
    if (!tl) return null;
    const s = TL.get(tl);
    if (s.kind === "document") return documentNow() - s.origin;
    const p = timelineProgressForRange(tl, { start: st.rangeStart, end: st.rangeEnd });
    return p === null ? null : p * progressScale(st);
}
function currentTimeOf(st) {
    if (st.holdTime !== null) return st.holdTime;
    const tt = tlTime(st);
    if (tt === null || st.startTime === null) return null;
    return (tt - st.startTime) * st.rate;
}
function playStateOf(st) {
    const ct = currentTimeOf(st);
    if (ct === null && st.pending === null) return "idle";
    if (st.pending === "pause" || (st.startTime === null && st.pending !== "play")) return "paused";
    if (ct !== null && ((st.rate > 0 && ct >= endOf(st)) || (st.rate < 0 && ct <= 0))) return "finished";
    return "running";
}
function toApiTime(st, v) {
    if (v === null) return null;
    return progressBased(st) ? percentValue((v / progressScale(st)) * 100) : v;
}
function fromApiTime(st, v) {
    if (v === null || v === undefined) return null;
    if (typeof v === "object" && "value" in v) {
        if (v.unit === "percent") return (v.value / 100) * progressScale(st);
        return Number(v.value);
    }
    const n = Number(v);
    if (!Number.isFinite(n)) throw typeErr("The provided time is non-finite");
    return n;
}

// Hooks used by effects.
function animationEffectTime(a) { return currentTimeOf(AN.get(a)); }
function animationPlaybackRate(a) { return AN.get(a).rate; }
function animationIsProgressBased(a) { return progressBased(AN.get(a)); }
function animationEffectChanged(a) {
    const st = AN.get(a);
    updateFinishedState(a, st, false, false);
    syncLive(a, st);
    applyDirty = true;
    requestTick();
}
function animationTargetChanged(a, oldTarget) {
    releaseTarget(oldTarget, a);
    animationEffectChanged(a);
}

function syncLive(a, st) {
    if (playStateOf(st) === "idle") live.delete(a);
    else live.add(a);
}

// ---- promises and events ----
function resolveReady(a, st) {
    if (!st.ready.settled) {
        st.ready.settled = true;
        st.ready.resolveFn(a);
    }
}
function newPendingReady(st) {
    if (!st.ready.settled) return; // reuse the pending one
    st.ready = deferred();
}
function queueEvent(a, st, type) {
    const tt = tlTime(st);
    pendingEvents.push({
        target: a, type,
        currentTime: type === "cancel" ? null : toApiTime(st, currentTimeOf(st)),
        timelineTime: tt === null ? null : tt,
    });
    requestTick();
}
function flushEvents() {
    while (pendingEvents.length) {
        const e = pendingEvents.shift();
        let event;
        try {
            event = new NativePlaybackEvent(e.type, {
                currentTime: typeof e.currentTime === "number" ? e.currentTime : null,
                timelineTime: e.timelineTime,
            });
        } catch (_) {
            event = new global.Event(e.type);
        }
        try { e.target.dispatchEvent(event); } catch (_) { /* listener errors are reported by dispatch */ }
    }
}

// Section 5.? "update an animation's finished state".
function updateFinishedState(a, st, didSeek, sync) {
    const end = endOf(st);
    const ct = currentTimeOf(st);
    const tt = tlTime(st);
    if (ct !== null && st.startTime !== null && st.pending === null) {
        if (st.rate > 0 && ct >= end) {
            st.holdTime = didSeek ? ct : st.prevCurrent === null ? end : Math.max(st.prevCurrent, end);
        } else if (st.rate < 0 && ct <= 0) {
            st.holdTime = didSeek ? ct : st.prevCurrent === null ? 0 : Math.min(st.prevCurrent, 0);
        } else if (st.rate !== 0 && tt !== null) {
            if (st.holdTime !== null) st.startTime = tt - st.holdTime / st.rate;
            st.holdTime = null;
        }
    }
    st.prevCurrent = currentTimeOf(st);
    const finishedNow = playStateOf(st) === "finished";
    if (finishedNow && !st.finished.settled) {
        const settle = () => {
            if (st.finished.settled || playStateOf(st) !== "finished") return;
            st.finished.settled = true;
            st.finished.resolveFn(a);
            queueEvent(a, st, "finish");
        };
        if (sync) settle(); else queueMicrotask(settle);
    } else if (!finishedNow && st.finished.settled && !st.finished.rejected) {
        st.finished = deferred();
    }
}

// Silently set the current time (section 5.5.?).
function setCurrentTimeInternal(a, st, seconds) {
    const tt = tlTime(st);
    if (st.holdTime !== null || st.startTime === null || tt === null || st.rate === 0) st.holdTime = seconds;
    else st.startTime = tt - seconds / st.rate;
    if (tt === null) st.startTime = null;
    if (st.pending === "pause") {
        st.holdTime = seconds;
        st.startTime = null;
        st.pending = null;
        resolveReady(a, st);
    }
    st.prevCurrent = null;
}

// Pending play/pause tasks run once the timeline is available (next frame).
function applyPending(a, st) {
    const tt = tlTime(st);
    if (st.pending === null || tt === null) return;
    const kind = st.pending;
    st.pending = null;
    if (kind === "pause") {
        if (st.holdTime === null && st.startTime !== null) st.holdTime = (tt - st.startTime) * st.rate;
        st.startTime = null;
        if (st.pendingRate !== null) { st.rate = st.pendingRate; st.pendingRate = null; }
    } else {
        if (st.pendingRate !== null) { st.rate = st.pendingRate; st.pendingRate = null; }
        if (st.holdTime !== null) {
            const end = endOf(st);
            if (progressBased(st) && st.rate > 0 && st.holdTime === 0) st.startTime = 0;
            else if (progressBased(st) && st.rate < 0 && st.holdTime === end) st.startTime = end;
            else if (st.rate === 0) st.startTime = tt;
            else st.startTime = tt - st.holdTime / st.rate;
            if (st.rate !== 0) st.holdTime = null;
        }
    }
    resolveReady(a, st);
    updateFinishedState(a, st, false, false);
}

function doPlay(a, st, autoRewind) {
    const abortedPause = st.pending === "pause";
    const hadPending = st.pending !== null;
    const rate = st.pendingRate !== null ? st.pendingRate : st.rate;
    const end = endOf(st);
    const ct = currentTimeOf(st);
    if (rate > 0 && autoRewind && (ct === null || ct < 0 || ct >= end)) st.holdTime = 0;
    else if (rate < 0 && autoRewind && (ct === null || ct <= 0 || ct > end)) {
        if (end === INF) throw domError("InvalidStateError", "Cannot play in reverse with an infinite effect end time.");
        st.holdTime = end;
    } else if (rate === 0 && ct === null) st.holdTime = 0;
    if (st.holdTime === null && !abortedPause && st.startTime !== null && st.pendingRate === null) {
        updateFinishedState(a, st, false, false);
        return;
    }
    if (st.holdTime !== null) st.startTime = null;
    if (st.pendingRate !== null) {
        const keep = currentTimeOf(st);
        if (st.holdTime === null && keep !== null) st.holdTime = keep;
        st.rate = st.pendingRate;
        st.pendingRate = null;
        st.startTime = null;
    }
    st.pending = "play";
    if (!hadPending) newPendingReady(st);
    live.add(a);
    requestTick();
    updateFinishedState(a, st, false, false);
}

function doPause(a, st) {
    if (st.pending === "pause") return;
    if (playStateOf(st) === "paused") return;
    const ct = currentTimeOf(st);
    if (ct === null) {
        if (st.rate >= 0) st.holdTime = 0;
        else {
            const end = endOf(st);
            if (end === INF) throw domError("InvalidStateError", "Cannot pause in reverse with an infinite effect end time.");
            st.holdTime = end;
        }
    }
    const hadPending = st.pending !== null;
    st.pending = "pause";
    if (!hadPending) newPendingReady(st);
    live.add(a);
    requestTick();
    updateFinishedState(a, st, false, false);
}

function doCancel(a, st) {
    if (playStateOf(st) !== "idle") {
        if (st.pending !== null) {
            st.pending = null;
            if (!st.ready.settled) {
                st.ready.settled = true;
                st.ready.rejectFn(domError("AbortError", "The animation was aborted."));
            }
            st.ready = resolvedDeferred(a);
        }
        if (!st.finished.settled) {
            st.finished.settled = true;
            st.finished.rejected = true;
            st.finished.rejectFn(domError("AbortError", "The animation was aborted."));
        }
        st.finished = deferred();
        queueEvent(a, st, "cancel");
    }
    st.holdTime = null;
    st.startTime = null;
    st.pending = null;
    st.pendingRate = null;
    st.prevCurrent = null;
    live.delete(a);
    const fx = effectOf(st);
    if (fx && fx.target) releaseTarget(fx.target, a);
    applyDirty = true;
    requestTick();
}

function doFinish(a, st) {
    if (st.rate === 0) throw domError("InvalidStateError", "Cannot finish an animation with a playback rate of 0.");
    if (st.pendingRate !== null) { st.rate = st.pendingRate; st.pendingRate = null; }
    const end = endOf(st);
    if (st.rate > 0 && end === INF) throw domError("InvalidStateError", "Cannot finish an animation with an infinite effect end time.");
    const limit = st.rate > 0 ? end : 0;
    setCurrentTimeInternal(a, st, limit);
    const tt = tlTime(st);
    if (st.startTime === null && tt !== null) st.startTime = tt - limit / st.rate;
    if (st.pending === "pause" && st.startTime !== null) { st.holdTime = null; st.pending = null; resolveReady(a, st); }
    if (st.pending === "play" && st.startTime !== null) { st.pending = null; resolveReady(a, st); }
    updateFinishedState(a, st, true, true);
    live.add(a);
    applyDirty = true;
    requestTick();
}

class Animation extends NativeEventTarget {
    constructor(effect, timeline) {
        super();
        if (effect === undefined) effect = null;
        if (effect !== null && !(effect instanceof AnimationEffect)) throw typeErr("Failed to construct 'Animation': parameter 1 is not of type 'AnimationEffect'.");
        if (timeline === undefined) timeline = documentTimeline(global.document);
        if (timeline !== null && !(timeline instanceof AnimationTimeline)) throw typeErr("Failed to construct 'Animation': parameter 2 is not of type 'AnimationTimeline'.");
        const st = {
            id: "", effect: null, timeline, startTime: null, holdTime: null, rate: 1, pendingRate: null,
            pending: null, prevCurrent: null, ready: null, finished: deferred(), replaceState: "active",
            seq: ++animationSerial, rangeStart: null, rangeEnd: null, handlers: {}, wrappers: {}, css: null,
        };
        st.ready = resolvedDeferred(this);
        AN.set(this, st);
        setAnimationEffect(this, st, effect);
    }
    get id() { return AS(this).id; }
    set id(v) { AS(this).id = String(v); }
    get effect() { return AS(this).effect; }
    set effect(value) {
        const st = AS(this);
        if (value !== null && !(value instanceof AnimationEffect)) throw typeErr("effect must be an AnimationEffect or null");
        if (st.css) throw domError("NotSupportedError", "The effect of a CSS animation cannot be replaced.");
        setAnimationEffect(this, st, value);
        updateFinishedState(this, st, false, false);
        syncLive(this, st);
        applyDirty = true;
        requestTick();
    }
    get timeline() { return AS(this).timeline; }
    set timeline(value) {
        const st = AS(this);
        if (value !== null && !(value instanceof AnimationTimeline)) throw typeErr("timeline must be an AnimationTimeline or null");
        if (value === st.timeline) return;
        if (st.css) throw domError("NotSupportedError", "The timeline of a CSS animation is controlled by style.");
        const prevState = playStateOf(st);
        const prevCt = currentTimeOf(st);
        st.timeline = value;
        if (prevState !== "idle" && prevCt !== null) {
            // Keep the current time across the switch; restart ticking against the new timeline.
            st.startTime = null;
            st.holdTime = prevCt;
            if (prevState === "running" || prevState === "finished") { st.pending = "play"; newPendingReady(st); }
        }
        updateFinishedState(this, st, false, false);
        syncLive(this, st);
        requestTick();
    }
    get startTime() { const st = AS(this); return toApiTime(st, st.startTime); }
    set startTime(value) {
        const st = AS(this);
        if (st.css) { cssUnsupported("startTime"); }
        const v = fromApiTime(st, value);
        const prev = currentTimeOf(st);
        if (st.pendingRate !== null) { st.rate = st.pendingRate; st.pendingRate = null; }
        if (v === null && st.startTime !== null && prev !== null) st.holdTime = prev;
        st.startTime = v;
        if (v !== null && st.rate !== 0) st.holdTime = null;
        if (st.pending !== null) { st.pending = null; resolveReady(this, st); }
        updateFinishedState(this, st, true, false);
        syncLive(this, st);
        applyDirty = true;
        requestTick();
    }
    get currentTime() { const st = AS(this); return toApiTime(st, currentTimeOf(st)); }
    set currentTime(value) {
        const st = AS(this);
        const v = fromApiTime(st, value);
        if (v === null) {
            if (currentTimeOf(st) !== null) throw typeErr("currentTime may not be set to null on a running animation");
            return;
        }
        if (st.css) { cssControl(this, st, "seek", v); return; }
        setCurrentTimeInternal(this, st, v);
        updateFinishedState(this, st, true, false);
        syncLive(this, st);
        applyDirty = true;
        requestTick();
    }
    get playbackRate() { return AS(this).rate; }
    set playbackRate(value) {
        const st = AS(this);
        if (st.css) cssUnsupported("playbackRate");
        const v = toDouble(value, "playbackRate");
        const prev = currentTimeOf(st);
        st.pendingRate = null;
        st.rate = v;
        if (prev !== null) setCurrentTimeInternal(this, st, prev);
        updateFinishedState(this, st, false, false);
        applyDirty = true;
        requestTick();
    }
    get playState() { return playStateOf(AS(this)); }
    get replaceState() { return AS(this).replaceState; }
    get pending() { return AS(this).pending !== null; }
    get ready() { return AS(this).ready.promise; }
    get finished() { return AS(this).finished.promise; }
    get rangeStart() { return AS(this).rangeStartText || "normal"; }
    set rangeStart(v) {
        const st = AS(this);
        st.rangeStart = parseRangeValue(v, false);
        st.rangeStartText = v == null ? null : typeof v === "string" ? v : null;
        requestTick();
    }
    get rangeEnd() { return AS(this).rangeEndText || "normal"; }
    set rangeEnd(v) {
        const st = AS(this);
        st.rangeEnd = parseRangeValue(v, true);
        st.rangeEndText = v == null ? null : typeof v === "string" ? v : null;
        requestTick();
    }
    play() {
        const st = AS(this);
        if (st.css) { cssControl(this, st, "play"); return; }
        doPlay(this, st, true);
    }
    pause() {
        const st = AS(this);
        if (st.css) { cssControl(this, st, "pause"); return; }
        doPause(this, st);
    }
    finish() {
        const st = AS(this);
        if (st.css) { cssControl(this, st, "finish"); return; }
        doFinish(this, st);
    }
    cancel() {
        const st = AS(this);
        if (st.css) { cssControl(this, st, "cancel"); return; }
        doCancel(this, st);
    }
    reverse() {
        const st = AS(this);
        if (st.css) cssUnsupported("reverse()");
        if (!st.timeline) throw domError("InvalidStateError", "Cannot reverse an animation with no active timeline.");
        const original = st.pendingRate;
        st.pendingRate = -(original !== null ? original : st.rate);
        try {
            doPlay(this, st, true);
        } catch (e) {
            st.pendingRate = original;
            throw e;
        }
    }
    updatePlaybackRate(value) {
        const st = AS(this);
        if (st.css) cssUnsupported("updatePlaybackRate()");
        const v = toDouble(value, "playbackRate");
        st.pendingRate = v;
        switch (playStateOf(st)) {
            case "idle": case "paused":
                st.rate = v;
                st.pendingRate = null;
                break;
            case "finished": {
                const tt = tlTime(st);
                const ct = currentTimeOf(st);
                if (tt !== null && ct !== null) st.startTime = v === 0 ? tt : tt - ct / v;
                st.rate = v;
                st.pendingRate = null;
                updateFinishedState(this, st, true, false);
                break;
            }
            default:
                doPlay(this, st, false);
        }
        applyDirty = true;
        requestTick();
    }
    persist() { AS(this).replaceState = "persisted"; }
    commitStyles() {
        const st = AS(this);
        const fx = effectOf(st);
        if (!fx || !fx.target) return;
        if (fx.pseudo) throw domError("NoModificationAllowedError", "Cannot commit styles of a pseudo-element effect.");
        if (!fx.target.isConnected) throw domError("InvalidStateError", "Cannot commit styles of an element that is not rendered.");
        commitEffectStyles(fx, this);
    }
}

function setAnimationEffect(a, st, effect) {
    if (st.effect === effect) return;
    const old = effectOf(st);
    if (old) { old.animation = null; if (old.target) releaseTarget(old.target, a); }
    if (effect) {
        const fx = FX.get(effect);
        if (fx.animation && fx.animation !== a) {
            const other = fx.animation;
            const ost = AN.get(other);
            ost.effect = null;
            fx.animation = null;
            updateFinishedState(other, ost, false, false);
            syncLive(other, ost);
        }
        fx.animation = a;
    }
    st.effect = effect;
}

for (const name of ["finish", "cancel", "remove"]) {
    Object.defineProperty(Animation.prototype, "on" + name, {
        get() { return AS(this).handlers[name] || null; },
        set(value) {
            const st = AS(this);
            st.handlers[name] = typeof value === "function" || (value !== null && typeof value === "object") ? value : null;
            if (!st.wrappers[name]) {
                const self = this;
                st.wrappers[name] = (event) => {
                    const h = st.handlers[name];
                    if (typeof h === "function") h.call(self, event);
                    else if (h && typeof h.handleEvent === "function") h.handleEvent(event);
                };
                this.addEventListener(name, st.wrappers[name]);
            }
        },
        enumerable: true, configurable: true,
    });
}

// ---- frame loop ----
function needsFrame() {
    if (pendingEvents.length || applyDirty) return true;
    for (const a of live) {
        const st = AN.get(a);
        if (st.pending !== null) return true;
        if (st.css) { if (st.css.active) return true; continue; }
        if (playStateOf(st) === "running" && !progressBased(st)) return true;
    }
    return false;
}

function frame(ts) {
    tickHandle = null;
    frameSerial++;
    frameTimeOverride = typeof ts === "number" ? ts : null;
    try {
        for (const a of Array.from(live)) {
            const st = AN.get(a);
            if (!st) continue;
            if (st.css) { if (st.css.syncedAt !== frameSerial) cssSync(a, st); continue; }
            if (st.pending !== null) applyPending(a, st);
            updateFinishedState(a, st, false, false);
            if (playStateOf(st) === "idle") live.delete(a);
        }
        removeReplacedAnimations();
        driveCssScrollTimelines();
        applyEffects();
        applyDirty = false;
        flushEvents();
    } finally {
        frameTimeOverride = null;
    }
    if (needsFrame()) requestTick();
}

// Section 5.5 "removing replaced animations".
function removeReplacedAnimations() {
    const candidates = [];
    for (const a of live) {
        const st = AN.get(a);
        if (st.css || st.replaceState !== "active") continue;
        const fx = effectOf(st);
        if (!fx || !fx.target || fx.pseudo) continue;
        if (playStateOf(st) !== "finished" || !effectIsInEffect(fx)) continue;
        if (st.pending !== null) continue;
        candidates.push([a, st, fx]);
    }
    if (candidates.length === 0) return;
    // Animations are replaced when every property they animate is overridden by a later
    // finished animation with replace composite on the same element.
    for (const [a, st, fx] of candidates) {
        const props = Array.from(fx.propFrames.keys());
        if (props.length === 0) continue;
        const replaced = props.every((p) => candidates.some(([b, bst, bfx]) => (
            b !== a && bst.seq > st.seq && bfx.target === fx.target && bfx.composite === "replace" && bfx.propFrames.has(p)
        )));
        if (!replaced) continue;
        st.replaceState = "removed";
        live.delete(a);
        releaseTarget(fx.target, a);
        queueEvent(a, st, "remove");
    }
}
