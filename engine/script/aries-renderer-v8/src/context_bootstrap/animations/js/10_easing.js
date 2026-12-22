// ---- Easing functions (CSS Easing Functions 1/2) ----

function makeCubicBezier(x1, y1, x2, y2) {
    const cx = 3 * x1, bx = 3 * (x2 - x1) - cx, ax = 1 - cx - bx;
    const cy = 3 * y1, by = 3 * (y2 - y1) - cy, ay = 1 - cy - by;
    const sx = (t) => ((ax * t + bx) * t + cx) * t;
    const sy = (t) => ((ay * t + by) * t + cy) * t;
    const dx = (t) => (3 * ax * t + 2 * bx) * t + cx;
    function solveX(x) {
        let t = x;
        for (let i = 0; i < 8; i++) {
            const e = sx(t) - x;
            if (Math.abs(e) < 1e-7) return t;
            const d = dx(t);
            if (Math.abs(d) < 1e-6) break;
            t -= e / d;
        }
        let lo = 0, hi = 1;
        t = x;
        if (t < lo) return lo;
        if (t > hi) return hi;
        for (let i = 0; i < 64 && lo < hi; i++) {
            const v = sx(t);
            if (Math.abs(v - x) < 1e-7) return t;
            if (x > v) lo = t; else hi = t;
            t = (hi - lo) / 2 + lo;
        }
        return t;
    }
    return (p) => {
        if (p < 0) {
            // Extrapolate along the start tangent.
            if (x1 > 0) return (p * y1) / x1;
            if (y1 === 0 && x2 > 0) return (p * y2) / x2;
            return 0;
        }
        if (p > 1) {
            if (x2 < 1) return 1 + ((p - 1) * (y2 - 1)) / (x2 - 1);
            if (x2 === 1 && x1 < 1) return 1 + ((p - 1) * (y1 - 1)) / (x1 - 1);
            return 1;
        }
        return sy(solveX(p));
    };
}

function makeSteps(count, position) {
    const jumps = position === "jump-none" ? count - 1 : position === "jump-both" ? count + 1 : count;
    const startsJump = position === "jump-start" || position === "jump-both";
    return (p) => {
        let step = Math.floor(p * count);
        if (startsJump) step += 1;
        if (p >= 0 && step < 0) step = 0;
        if (p <= 1 && step > jumps) step = jumps;
        return step / jumps;
    };
}

function makeLinearPoints(points) {
    // points: [{out, at}] with `at` already resolved and non-decreasing.
    return (p) => {
        if (points.length === 1) return points[0].out;
        let i = 0;
        if (p >= points[points.length - 1].at) i = points.length - 2;
        else if (p > points[0].at) {
            while (i < points.length - 2 && p >= points[i + 1].at) i++;
        }
        const a = points[i], b = points[i + 1];
        if (b.at === a.at) return p < a.at ? a.out : b.out;
        return lerp(a.out, b.out, (p - a.at) / (b.at - a.at));
    };
}

const NUM_RE = "[+-]?(?:\\d+\\.?\\d*|\\.\\d+)(?:[eE][+-]?\\d+)?";
const NUMBER_ONLY = new RegExp("^" + NUM_RE + "$");

function parseLinearEasing(inner) {
    const entries = [];
    for (const part of splitTop(inner, ",")) {
        const bits = splitTop(part, " ");
        if (bits.length < 1 || bits.length > 3) return null;
        if (!NUMBER_ONLY.test(bits[0])) return null;
        const entry = { out: parseFloat(bits[0]), at: null, at2: null };
        for (let i = 1; i < bits.length; i++) {
            const m = /^([+-]?(?:\d+\.?\d*|\.\d+))%$/.exec(bits[i]);
            if (!m) return null;
            const v = parseFloat(m[1]) / 100;
            if (i === 1) entry.at = v; else entry.at2 = v;
        }
        entries.push(entry);
    }
    if (entries.length < 2) return null;
    const points = [];
    for (const e of entries) {
        points.push({ out: e.out, at: e.at });
        if (e.at2 !== null) points.push({ out: e.out, at: e.at2 });
    }
    if (points[0].at === null) points[0].at = 0;
    if (points[points.length - 1].at === null) points[points.length - 1].at = 1;
    let high = -INF;
    for (const p of points) {
        if (p.at !== null) { if (p.at < high) p.at = high; high = p.at; }
    }
    for (let i = 0; i < points.length; i++) {
        if (points[i].at !== null) continue;
        let j = i;
        while (points[j].at === null) j++;
        const from = points[i - 1].at, to = points[j].at;
        for (let k = i; k < j; k++) points[k].at = from + ((to - from) * (k - i + 1)) / (j - i + 1);
    }
    return makeLinearPoints(points);
}

const EASING_KEYWORDS = {
    linear: [0, 0, 1, 1],
    ease: [0.25, 0.1, 0.25, 1],
    "ease-in": [0.42, 0, 1, 1],
    "ease-out": [0, 0, 0.58, 1],
    "ease-in-out": [0.42, 0, 0.58, 1],
};

const LINEAR_EASING = { text: "linear", fn: (p) => p, linear: true };

// Returns { text, fn } or null when `text` is not a valid <easing-function>.
function parseEasing(text) {
    text = String(text).trim();
    const lower = text.toLowerCase();
    if (lower === "linear") return LINEAR_EASING;
    if (lower in EASING_KEYWORDS) {
        const [a, b, c, d] = EASING_KEYWORDS[lower];
        return { text: lower, fn: makeCubicBezier(a, b, c, d) };
    }
    if (lower === "step-start") return { text: "step-start", fn: makeSteps(1, "jump-start") };
    if (lower === "step-end") return { text: "step-end", fn: makeSteps(1, "jump-end") };
    let m = /^cubic-bezier\((.*)\)$/i.exec(text);
    if (m) {
        const args = splitTop(m[1], ",");
        if (args.length !== 4 || !args.every((a) => NUMBER_ONLY.test(a))) return null;
        const [x1, y1, x2, y2] = args.map(parseFloat);
        if (x1 < 0 || x1 > 1 || x2 < 0 || x2 > 1) return null;
        return { text: "cubic-bezier(" + [x1, y1, x2, y2].map(trimNum).join(", ") + ")", fn: makeCubicBezier(x1, y1, x2, y2) };
    }
    m = /^steps\((.*)\)$/i.exec(text);
    if (m) {
        const args = splitTop(m[1], ",");
        if (args.length < 1 || args.length > 2 || !/^\+?\d+$/.test(args[0])) return null;
        const count = parseInt(args[0], 10);
        let position = (args[1] || "end").toLowerCase();
        if (position === "start") position = "jump-start";
        if (position === "end") position = "jump-end";
        if (!["jump-start", "jump-end", "jump-none", "jump-both"].includes(position)) return null;
        if (count < 1 || (position === "jump-none" && count < 2)) return null;
        return { text: "steps(" + count + (args[1] ? ", " + args[1].toLowerCase() : "") + ")", fn: makeSteps(count, position) };
    }
    m = /^linear\((.*)\)$/i.exec(text);
    if (m) {
        const fn = parseLinearEasing(m[1]);
        return fn ? { text, fn } : null;
    }
    return null;
}
