// ---- Timing model (Web Animations 1, section 3 and 4) ----

const FILL_MODES = ["none", "forwards", "backwards", "both", "auto"];
const DIRECTIONS = ["normal", "reverse", "alternate", "alternate-reverse"];
const COMPOSITES = ["replace", "add", "accumulate"];
const KEYFRAME_COMPOSITES = ["replace", "add", "accumulate", "auto"];
const ITERATION_COMPOSITES = ["replace", "accumulate"];

function defaultTiming() {
    return {
        delay: 0, endDelay: 0, fill: "auto", iterationStart: 0, iterations: 1,
        duration: "auto", direction: "normal", easing: LINEAR_EASING,
    };
}

function toDouble(value, member) {
    const n = Number(value);
    if (!Number.isFinite(n)) throw typeErr("Failed to read the '" + member + "' member: The provided double value is non-finite.");
    return n;
}

function validateTiming(t) {
    if (t.iterationStart < 0) throw typeErr("iterationStart must be non-negative");
    if (t.iterations < 0 || Number.isNaN(t.iterations)) throw typeErr("iterations must be non-negative");
    if (t.duration !== "auto" && (Number.isNaN(t.duration) || t.duration < 0)) throw typeErr("duration must be non-negative or 'auto'");
}

// Reads the timing members present in `input` (a dictionary) into `timing`.
function readTimingMembers(timing, input) {
    if (input.delay !== undefined) timing.delay = toDouble(input.delay, "delay");
    if (input.endDelay !== undefined) timing.endDelay = toDouble(input.endDelay, "endDelay");
    if (input.fill !== undefined) {
        const fill = String(input.fill);
        if (!FILL_MODES.includes(fill)) throw typeErr("'" + fill + "' is not a valid FillMode");
        timing.fill = fill;
    }
    if (input.iterationStart !== undefined) timing.iterationStart = toDouble(input.iterationStart, "iterationStart");
    if (input.iterations !== undefined) {
        const n = Number(input.iterations);
        if (Number.isNaN(n)) throw typeErr("iterations is not a number");
        timing.iterations = n;
    }
    if (input.duration !== undefined) {
        if (typeof input.duration === "string") {
            if (input.duration !== "auto") throw typeErr("duration must be a number or 'auto'");
            timing.duration = "auto";
        } else if (input.duration !== null && typeof input.duration === "object" && "value" in input.duration) {
            timing.duration = Number(input.duration.value); // CSSNumericValue percent / ms
        } else timing.duration = Number(input.duration);
    }
    if (input.direction !== undefined) {
        const direction = String(input.direction);
        if (!DIRECTIONS.includes(direction)) throw typeErr("'" + direction + "' is not a valid PlaybackDirection");
        timing.direction = direction;
    }
    if (input.easing !== undefined) {
        const easing = parseEasing(input.easing);
        if (!easing) throw typeErr("'" + input.easing + "' is not a valid easing function");
        timing.easing = easing;
    }
    validateTiming(timing);
}

// `input` is undefined, a number (duration) or a dictionary.
function normalizeTiming(input) {
    const timing = defaultTiming();
    if (input === undefined || input === null) return timing;
    if (typeof input === "object") {
        readTimingMembers(timing, input);
        return timing;
    }
    timing.duration = Number(input);
    validateTiming(timing);
    return timing;
}

function activeDurationOf(timing, autoDuration) {
    const duration = timing.duration === "auto" ? autoDuration : timing.duration;
    if (duration === 0 || timing.iterations === 0) return 0;
    return duration * timing.iterations;
}
function endTimeOf(timing, autoDuration) {
    return Math.max(timing.delay + activeDurationOf(timing, autoDuration) + timing.endDelay, 0);
}

// Section 4.5 to 4.9. `localTime` may be null (idle). `backwards` is true when the
// associated animation plays in reverse (playback rate < 0).
function computeTiming(timing, localTime, backwards, autoDuration) {
    const duration = timing.duration === "auto" ? autoDuration : timing.duration;
    const activeDuration = activeDurationOf(timing, autoDuration);
    const endTime = endTimeOf(timing, autoDuration);
    const result = {
        phase: "idle", activeTime: null, overallProgress: null, simpleProgress: null,
        currentIteration: null, directedProgress: null, progress: null,
        duration, activeDuration, endTime, localTime,
    };
    if (localTime === null || localTime === undefined || Number.isNaN(localTime)) return result;
    const beforeBoundary = Math.max(Math.min(timing.delay, endTime), 0);
    const afterBoundary = Math.max(Math.min(timing.delay + activeDuration, endTime), 0);
    let phase;
    if (localTime < beforeBoundary || (backwards && localTime === beforeBoundary)) phase = "before";
    else if (localTime > afterBoundary || (!backwards && localTime === afterBoundary)) phase = "after";
    else phase = "active";
    result.phase = phase;
    const fill = timing.fill === "auto" ? "none" : timing.fill;
    let activeTime = null;
    if (phase === "before") {
        if (fill === "backwards" || fill === "both") activeTime = Math.max(localTime - timing.delay, 0);
    } else if (phase === "active") {
        activeTime = localTime - timing.delay;
    } else if (fill === "forwards" || fill === "both") {
        activeTime = Math.max(Math.min(localTime - timing.delay, activeDuration), 0);
    }
    result.activeTime = activeTime;
    if (activeTime === null) return result;

    let overall;
    if (duration === 0) overall = phase === "before" ? 0 : timing.iterations;
    else overall = activeTime / duration;
    overall += timing.iterationStart;
    result.overallProgress = overall;

    let simple;
    if (!Number.isFinite(overall)) simple = timing.iterationStart % 1;
    else simple = overall % 1;
    if (simple === 0 && (phase === "active" || phase === "after") && activeTime === activeDuration && timing.iterations !== 0) simple = 1;
    result.simpleProgress = simple;

    let iteration;
    if (phase === "after" && timing.iterations === INF) iteration = INF;
    else if (simple === 1) iteration = Math.floor(overall) - 1;
    else iteration = Math.floor(overall);
    result.currentIteration = iteration;

    let reversed;
    const iterForDirection = Number.isFinite(iteration) ? iteration : 0;
    switch (timing.direction) {
        case "reverse": reversed = true; break;
        case "alternate": reversed = iterForDirection % 2 === 1; break;
        case "alternate-reverse": reversed = iterForDirection % 2 === 0; break;
        default: reversed = false;
    }
    result.directedProgress = reversed ? 1 - simple : simple;
    result.progress = timing.easing.fn(result.directedProgress);
    return result;
}

function serializeTiming(timing) {
    return {
        delay: timing.delay, endDelay: timing.endDelay, fill: timing.fill,
        iterationStart: timing.iterationStart, iterations: timing.iterations,
        duration: timing.duration, direction: timing.direction, easing: timing.easing.text,
    };
}

// ---- Keyframes (Web Animations 1, section 6) ----

let scratchElement = null;
function expandProperty(kebab, value) {
    if (kebab.startsWith("--")) return [[kebab, value]];
    try {
        if (!scratchElement) scratchElement = global.document.createElement("div");
        const style = scratchElement.style;
        style.cssText = "";
        style.setProperty(kebab, value);
        if (style.length === 0) return null; // invalid value or unknown property
        if (style.length === 1 && style.item(0) === kebab) return [[kebab, value]];
        const out = [];
        for (let i = 0; i < style.length; i++) {
            const name = style.item(i);
            out.push([name, style.getPropertyValue(name)]);
        }
        return out;
    } catch (_) {
        return [[kebab, value]];
    }
}

const KEYFRAME_SPECIAL = new Set(["offset", "easing", "composite", "computedOffset"]);

function readOffset(value) {
    if (value === undefined || value === null) return null;
    const n = Number(value);
    if (!Number.isFinite(n)) throw typeErr("Keyframe offset must be a finite number or null");
    return n;
}
function readKeyframeEasing(value) {
    if (value === undefined) return LINEAR_EASING;
    const easing = parseEasing(value);
    if (!easing) throw typeErr("'" + value + "' is not a valid easing function");
    return easing;
}
function readKeyframeComposite(value) {
    if (value === undefined) return "auto";
    const s = String(value);
    if (!KEYFRAME_COMPOSITES.includes(s)) throw typeErr("'" + s + "' is not a valid CompositeOperationOrAuto");
    return s;
}
function addKeyframeProperty(props, key, value) {
    if (value === undefined || value === null) return;
    const expanded = expandProperty(camelToKebab(key), String(value));
    if (!expanded) return;
    for (const [name, text] of expanded) props.set(name, text);
}

function processKeyframes(input) {
    if (input === null || input === undefined) return [];
    if (typeof input !== "object") throw typeErr("Keyframes must be an object or an iterable of objects");
    const frames = [];
    if (typeof input[Symbol.iterator] === "function") {
        for (const item of input) {
            if (item !== null && typeof item !== "object") throw typeErr("Each keyframe must be an object");
            const props = new Map();
            const frame = { offset: null, easing: LINEAR_EASING, composite: "auto", props };
            if (item) {
                frame.offset = readOffset(item.offset);
                frame.easing = readKeyframeEasing(item.easing);
                frame.composite = readKeyframeComposite(item.composite);
                for (const key of Object.keys(item)) {
                    if (!KEYFRAME_SPECIAL.has(key)) addKeyframeProperty(props, key, item[key]);
                }
            }
            frames.push(frame);
        }
        return frames;
    }
    // Property-indexed form: { opacity: [0, 1], offset: [0, 1], easing: ... }.
    const asArray = (v) => (v === undefined ? [] : Array.isArray(v) ? v : [v]);
    const offsets = asArray(input.offset);
    const easings = asArray(input.easing);
    const composites = asArray(input.composite);
    for (const key of Object.keys(input)) {
        if (KEYFRAME_SPECIAL.has(key)) continue;
        const raw = input[key];
        const values = Array.isArray(raw) ? raw : typeof raw === "string" || typeof raw === "number" ? [raw] : Array.from(raw ?? []);
        const n = values.length;
        values.forEach((value, i) => {
            if (value === undefined || value === null) return;
            const props = new Map();
            addKeyframeProperty(props, key, value);
            if (props.size === 0) return;
            let offset = i < offsets.length ? readOffset(offsets[i]) : null;
            if (offsets.length === 0) offset = n === 1 ? 1 : i / (n - 1);
            frames.push({
                offset,
                easing: easings.length ? readKeyframeEasing(easings[i % easings.length]) : LINEAR_EASING,
                composite: composites.length ? readKeyframeComposite(composites[i % composites.length]) : "auto",
                props,
            });
        });
    }
    // Stable sort by offset (null offsets keep their relative order at the end).
    return frames
        .map((f, i) => [f, i])
        .sort((a, b) => ((a[0].offset ?? 2) - (b[0].offset ?? 2)) || a[1] - b[1])
        .map((p) => p[0]);
}

function computeKeyframeOffsets(frames) {
    let last = -INF;
    for (const f of frames) {
        if (f.offset === null) continue;
        if (f.offset < 0 || f.offset > 1) throw typeErr("Keyframe offsets must be between 0 and 1");
        if (f.offset < last) throw typeErr("Keyframe offsets must be in ascending order");
        last = f.offset;
    }
    frames.forEach((f) => { f.computedOffset = f.offset; });
    if (frames.length === 0) return frames;
    if (frames.length > 1 && frames[0].computedOffset === null) frames[0].computedOffset = 0;
    if (frames[frames.length - 1].computedOffset === null) frames[frames.length - 1].computedOffset = 1;
    for (let i = 1; i < frames.length - 1; i++) {
        if (frames[i].computedOffset !== null) continue;
        let j = i;
        while (frames[j].computedOffset === null) j++;
        const from = frames[i - 1].computedOffset, to = frames[j].computedOffset;
        for (let k = i; k < j; k++) frames[k].computedOffset = from + ((to - from) * (k - i + 1)) / (j - i + 1);
        i = j;
    }
    return frames;
}

// Per-property keyframe lists used for sampling.
function buildPropertyFrames(frames) {
    const map = new Map();
    for (const f of frames) {
        for (const [prop, text] of f.props) {
            if (!map.has(prop)) map.set(prop, []);
            map.get(prop).push({
                offset: f.computedOffset, text, value: parseValue(prop, text),
                easing: f.easing, composite: f.composite,
            });
        }
    }
    return map;
}

const IMPLICIT_EASING = LINEAR_EASING;

// Samples one property of an effect (section 6.? "calculating the result of an effect").
// `underlying()` lazily supplies the underlying value as a parsed value.
function sampleProperty(list, prop, progress, iteration, effectComposite, iterationComposite, underlying) {
    const pts = list.slice();
    if (pts[0].offset > 0) pts.unshift({ offset: 0, implicit: true, easing: IMPLICIT_EASING, composite: "replace" });
    if (pts[pts.length - 1].offset < 1) pts.push({ offset: 1, implicit: true, easing: IMPLICIT_EASING, composite: "replace" });
    if (pts.length === 1) pts.push(pts[0]);
    const valueOf = (pt) => {
        if (pt.implicit) return underlying();
        const comp = pt.composite === "auto" ? effectComposite : pt.composite;
        if (comp === "add") return addValues(underlying(), pt.value, false);
        if (comp === "accumulate") return addValues(underlying(), pt.value, true);
        return pt.value;
    };
    let i = pts.length - 2;
    if (progress < pts[0].offset) i = 0;
    else {
        for (let j = 0; j < pts.length - 1; j++) {
            if (progress < pts[j + 1].offset) { i = j; break; }
        }
    }
    const a = pts[i], b = pts[i + 1];
    const width = b.offset - a.offset;
    let t = width === 0 ? (progress < a.offset ? 0 : 1) : (progress - a.offset) / width;
    t = a.easing.fn(t);
    let value = interpolateValues(valueOf(a), valueOf(b), t);
    if (iterationComposite === "accumulate" && iteration > 0 && Number.isFinite(iteration)) {
        value = addValues(repeatAccumulate(valueOf(pts[pts.length - 1]), iteration), value, true);
    }
    return value;
}
