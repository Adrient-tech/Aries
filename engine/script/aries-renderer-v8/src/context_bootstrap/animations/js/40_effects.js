// ---- AnimationEffect / KeyframeEffect ----

const FX = new WeakMap(); // effect -> internal state
const ILLEGAL = Symbol("illegal");

function fxState(effect) {
    const state = FX.get(effect);
    if (!state) throw typeErr("Illegal invocation");
    return state;
}

// Local time of an effect = current time of its animation (null while idle).
function effectLocalTime(state) {
    return state.animation ? animationEffectTime(state.animation) : null;
}
function effectAutoDuration(state) {
    return state.animation && animationIsProgressBased(state.animation) ? 100 : 0;
}
function effectComputed(state) {
    const backwards = !!state.animation && animationPlaybackRate(state.animation) < 0;
    return computeTiming(state.timing, effectLocalTime(state), backwards, effectAutoDuration(state));
}

class AnimationEffect {
    constructor() {
        if (new.target === AnimationEffect) throw typeErr("Illegal constructor");
    }
    getTiming() {
        return serializeTiming(fxState(this).timing);
    }
    getComputedTiming() {
        const state = fxState(this);
        const c = effectComputed(state);
        const timing = serializeTiming(state.timing);
        timing.fill = timing.fill === "auto" ? "none" : timing.fill;
        timing.duration = c.duration;
        timing.endTime = c.endTime;
        timing.activeDuration = c.activeDuration;
        timing.localTime = c.localTime;
        timing.progress = c.progress;
        timing.currentIteration = c.currentIteration;
        return timing;
    }
    updateTiming(input) {
        const state = fxState(this);
        if (state.cssManaged) throw domError("NotSupportedError", "Timing of CSS animations is controlled by style.");
        if (input !== undefined && input !== null && typeof input !== "object") throw typeErr("Timing must be an object");
        const timing = Object.assign({}, state.timing);
        if (input) readTimingMembers(timing, input);
        state.timing = timing;
        if (state.animation) animationEffectChanged(state.animation);
    }
}

function validatePseudo(value) {
    if (value === null || value === undefined) return null;
    const s = String(value);
    if (!/^::?(before|after|marker|backdrop|first-line|first-letter|placeholder|selection|file-selector-button|view-transition(?:-[a-z-]+)?(?:\(.*\))?|highlight\(.*\)|-webkit-[a-z-]+)$/i.test(s)) {
        throw domError("SyntaxError", "'" + s + "' is not a valid pseudo-element selector.");
    }
    return s.replace(/^:(?!:)/, "::");
}

function setEffectKeyframes(state, input) {
    const frames = computeKeyframeOffsets(processKeyframes(input));
    state.frames = frames;
    state.propFrames = buildPropertyFrames(frames);
}

class KeyframeEffect extends AnimationEffect {
    constructor(targetOrSource, keyframes, options) {
        super();
        let state;
        if (arguments.length === 1 && targetOrSource instanceof KeyframeEffect) {
            const src = fxState(targetOrSource);
            state = {
                timing: Object.assign({}, src.timing), animation: null, target: src.target, pseudo: src.pseudo,
                frames: src.frames.map((f) => ({ ...f, props: new Map(f.props) })), propFrames: null,
                composite: src.composite, iterationComposite: src.iterationComposite, cssManaged: false,
            };
            state.propFrames = buildPropertyFrames(state.frames);
        } else {
            if (targetOrSource !== null && !(targetOrSource instanceof global.Element)) {
                throw typeErr("Failed to construct 'KeyframeEffect': parameter 1 is not of type 'Element'.");
            }
            state = {
                timing: normalizeTiming(options), animation: null, target: targetOrSource, pseudo: null,
                frames: [], propFrames: new Map(), composite: "replace", iterationComposite: "replace", cssManaged: false,
            };
            if (options !== null && typeof options === "object") {
                if (options.composite !== undefined) {
                    const c = String(options.composite);
                    if (!COMPOSITES.includes(c)) throw typeErr("'" + c + "' is not a valid CompositeOperation");
                    state.composite = c;
                }
                if (options.iterationComposite !== undefined) {
                    const c = String(options.iterationComposite);
                    if (!ITERATION_COMPOSITES.includes(c)) throw typeErr("'" + c + "' is not a valid IterationCompositeOperation");
                    state.iterationComposite = c;
                }
                state.pseudo = validatePseudo(options.pseudoElement);
            }
            setEffectKeyframes(state, keyframes);
        }
        FX.set(this, state);
    }
    get target() { return fxState(this).target; }
    set target(value) {
        const state = fxState(this);
        if (value !== null && !(value instanceof global.Element)) throw typeErr("target must be an Element or null");
        if (state.cssManaged) throw domError("NotSupportedError", "The target of a CSS animation cannot change.");
        const old = state.target;
        state.target = value;
        if (state.animation) animationTargetChanged(state.animation, old);
    }
    get pseudoElement() { return fxState(this).pseudo; }
    set pseudoElement(value) {
        const state = fxState(this);
        state.pseudo = validatePseudo(value);
        if (state.animation) animationEffectChanged(state.animation);
    }
    get composite() { return fxState(this).composite; }
    set composite(value) {
        const c = String(value);
        if (!COMPOSITES.includes(c)) return;
        fxState(this).composite = c;
        const state = fxState(this);
        if (state.animation) animationEffectChanged(state.animation);
    }
    get iterationComposite() { return fxState(this).iterationComposite; }
    set iterationComposite(value) {
        const c = String(value);
        if (!ITERATION_COMPOSITES.includes(c)) return;
        const state = fxState(this);
        state.iterationComposite = c;
        if (state.animation) animationEffectChanged(state.animation);
    }
    getKeyframes() {
        const state = fxState(this);
        return state.frames.map((f) => {
            const out = {
                offset: f.offset, computedOffset: f.computedOffset, easing: f.easing.text, composite: f.composite,
            };
            for (const [prop, text] of f.props) out[kebabToCamel(prop)] = text;
            return out;
        });
    }
    setKeyframes(keyframes) {
        const state = fxState(this);
        if (state.cssManaged) throw domError("NotSupportedError", "Keyframes of CSS animations are controlled by @keyframes.");
        setEffectKeyframes(state, keyframes);
        if (state.animation) animationEffectChanged(state.animation);
    }
}

// Creates an effect for CSS animation / transition objects (timing driven by style).
function makeCssEffect(target, pseudo, timing, frames) {
    const effect = new KeyframeEffect(null, null, undefined);
    const state = FX.get(effect);
    state.target = target;
    state.pseudo = pseudo || null;
    state.timing = timing;
    state.cssManaged = true;
    state.frames = computeKeyframeOffsets(frames);
    state.propFrames = buildPropertyFrames(state.frames);
    return effect;
}

// Result of an effect for one property: the sampled parsed value, or null when the
// effect does not affect the property right now.
function effectSampleProperty(state, prop, underlying) {
    const c = effectComputed(state);
    if (c.progress === null) return null;
    const list = state.propFrames.get(prop);
    if (!list) return null;
    return sampleProperty(list, prop, c.progress, c.currentIteration, state.composite, state.iterationComposite, underlying);
}

// Is this effect "current" (before/active, or after while playing in reverse)?
function effectIsCurrent(state) {
    const c = effectComputed(state);
    if (c.phase === "before" || c.phase === "active") return true;
    return c.phase === "after" && !!state.animation && animationPlaybackRate(state.animation) < 0;
}
function effectIsInEffect(state) {
    return effectComputed(state).activeTime !== null;
}
