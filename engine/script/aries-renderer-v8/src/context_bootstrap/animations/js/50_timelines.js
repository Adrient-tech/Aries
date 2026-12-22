// ---- Timelines: DocumentTimeline, ScrollTimeline, ViewTimeline ----

const TL = new WeakMap(); // timeline -> internal state
let frameTimeOverride = null; // set while the animation frame callback runs

function tlState(timeline) {
    const state = TL.get(timeline);
    if (!state) throw typeErr("Illegal invocation");
    return state;
}
function documentNow() {
    return frameTimeOverride !== null ? frameTimeOverride : perfNow();
}
function percentValue(v) {
    if (v === null) return null;
    if (typeof global.CSSUnitValue === "function") {
        try { return new global.CSSUnitValue(v, "percent"); } catch (_) { /* fall through */ }
    }
    return v;
}
function pxValue(v) {
    if (typeof global.CSSUnitValue === "function") {
        try { return new global.CSSUnitValue(v, "px"); } catch (_) { /* fall through */ }
    }
    return v;
}

class AnimationTimeline {
    constructor() {
        if (new.target === AnimationTimeline) throw typeErr("Illegal constructor");
    }
    get currentTime() {
        const s = tlState(this);
        if (s.kind === "document") return documentNow() - s.origin;
        const p = s.progress();
        return p === null ? null : percentValue(p * 100);
    }
    get duration() {
        return tlState(this).kind === "document" ? null : percentValue(100);
    }
}

class DocumentTimeline extends AnimationTimeline {
    constructor(options) {
        super();
        let origin = 0;
        if (options !== undefined && options !== null) {
            if (typeof options !== "object") throw typeErr("DocumentTimelineOptions must be an object");
            if (options.originTime !== undefined) origin = toDouble(options.originTime, "originTime");
        }
        TL.set(this, { kind: "document", origin });
    }
}

// ---- scroll geometry ----
function scrollingRoot() {
    return global.document.scrollingElement || global.document.documentElement;
}
function isVerticalAxis(element, axis) {
    if (axis === "y") return true;
    if (axis === "x") return false;
    let vertical = false; // block axis of horizontal writing modes is y
    try {
        const wm = getComputed(element).writingMode || "horizontal-tb";
        vertical = wm.startsWith("vertical") || wm.startsWith("sideways");
    } catch (_) { /* default */ }
    return axis === "block" ? !vertical : vertical;
}
function isScrollContainer(element, vertical) {
    const root = scrollingRoot();
    if (element === root || element === global.document.documentElement) return true;
    try {
        const cs = getComputed(element);
        const overflow = vertical ? cs.overflowY : cs.overflowX;
        return overflow !== "visible" && overflow !== "clip" && overflow !== "";
    } catch (_) {
        return false;
    }
}
function scrollMetrics(source, vertical) {
    if (!source || !isScrollContainer(source, vertical)) return null;
    const root = scrollingRoot();
    const el = source === global.document.documentElement ? root : source;
    const offset = Math.abs(vertical ? el.scrollTop : el.scrollLeft);
    const size = vertical ? el.clientHeight : el.clientWidth;
    const max = (vertical ? el.scrollHeight : el.scrollWidth) - size;
    return { offset, size, max };
}

function readAxis(value) {
    if (value === undefined) return "block";
    const s = String(value);
    if (!["block", "inline", "x", "y"].includes(s)) throw typeErr("'" + s + "' is not a valid ScrollAxis");
    return s;
}

class ScrollTimeline extends AnimationTimeline {
    constructor(options) {
        super();
        if (options !== undefined && options !== null && typeof options !== "object") throw typeErr("ScrollTimelineOptions must be an object");
        const source = options && options.source !== undefined ? options.source : scrollingRoot();
        if (source !== null && !(source instanceof global.Element)) throw typeErr("source must be an Element or null");
        const axis = readAxis(options ? options.axis : undefined);
        const self = this;
        TL.set(this, {
            kind: "scroll", source, axis,
            scroller: () => {
                const m = source ? scrollMetrics(source, isVerticalAxis(source, axis)) : null;
                return m && m.max > 0 ? m : null;
            },
            progress() {
                const m = this.scroller();
                return m ? m.offset / m.max : null;
            },
            // [rangeStartPos, rangeEndPos, scrollPos] in scroll pixels, for an animation's range.
            positions(range) {
                const m = this.scroller();
                if (!m) return null;
                return resolveRange(null, m, range, m.offset);
            },
        });
        void self;
    }
    get source() { return tlState(this).source; }
    get axis() { return tlState(this).axis; }
}

function parseInset(value, size) {
    if (value === undefined || value === null) return [0, 0];
    const parts = Array.isArray(value) ? value : splitTop(String(value), " ");
    if (parts.length < 1 || parts.length > 2) throw typeErr("inset must have one or two values");
    const one = (p) => {
        if (typeof p === "number") return p;
        if (p && typeof p === "object" && "value" in p) {
            return p.unit === "percent" ? (p.value / 100) * size : p.value;
        }
        const s = String(p).trim();
        if (s === "auto") return 0;
        const m = DIM_RE.exec(s);
        if (!m) { if (s === "0") return 0; throw typeErr("Invalid inset '" + s + "'"); }
        if (m[2] === "%") return (parseFloat(m[1]) / 100) * size;
        if (m[2] === "px") return parseFloat(m[1]);
        throw typeErr("Only px and % insets are supported");
    };
    const a = one(parts[0]);
    return [a, parts.length === 2 ? one(parts[1]) : a];
}

function nearestScroller(subject, vertical) {
    for (let el = subject.parentElement; el; el = el.parentElement) {
        if (el !== global.document.documentElement && el !== global.document.body && isScrollContainer(el, vertical)) return el;
        if (el === global.document.body && isScrollContainer(el, vertical)) {
            // body only scrolls itself when it is an explicit scroll container.
            try { if (getComputed(el).overflowY !== "visible") return el; } catch (_) { /* ignore */ }
        }
    }
    return scrollingRoot();
}

function viewGeometry(state) {
    const subject = state.subject;
    if (!subject || !subject.isConnected) return null;
    const vertical = isVerticalAxis(subject, state.axis);
    const scroller = nearestScroller(subject, vertical);
    const m = scrollMetrics(scroller, vertical);
    if (!m) return null;
    const rect = subject.getBoundingClientRect();
    const isRoot = scroller === scrollingRoot();
    let start;
    if (isRoot) start = (vertical ? rect.top : rect.left) + m.offset;
    else {
        const sr = scroller.getBoundingClientRect();
        const border = vertical ? scroller.clientTop : scroller.clientLeft;
        start = (vertical ? rect.top - sr.top : rect.left - sr.left) - border + m.offset;
    }
    const size = vertical ? rect.height : rect.width;
    const [a, b] = parseInset(state.inset, m.size);
    return { S: start, T: size, V: m.size, a, b, offset: m.offset };
}

const VIEW_RANGE_NAMES = ["cover", "contain", "entry", "exit", "entry-crossing", "exit-crossing"];
function viewRange(g, name) {
    const cs = g.S - g.V + g.b;
    const ce = g.S + g.T - g.a;
    const conA = g.S + g.T - g.V + g.b, conB = g.S - g.a;
    const conStart = Math.min(conA, conB), conEnd = Math.max(conA, conB);
    switch (name) {
        case "contain": return [conStart, conEnd];
        case "entry": return [cs, conStart];
        case "exit": return [conEnd, ce];
        case "entry-crossing": return [cs, cs + g.T];
        case "exit-crossing": return [ce - g.T, ce];
        default: return [cs, ce];
    }
}

// range: { start: spec|null, end: spec|null } where spec = { name|null, pct, px }
// Resolve to scroll positions [start, end, current]. `g` is view geometry or null (scroll timeline).
function resolveRange(g, m, range, current) {
    const base = (name) => (g ? viewRange(g, name || "cover") : [0, m.max]);
    const pos = (spec, isEnd) => {
        if (!spec) {
            const b = base("cover");
            return isEnd ? b[1] : b[0];
        }
        const b = base(spec.name);
        return b[0] + (b[1] - b[0]) * spec.pct + spec.px;
    };
    return [pos(range && range.start, false), pos(range && range.end, true), current];
}

function parseRangeValue(value, isEnd) {
    if (value === undefined || value === null) return null;
    let name = null, pct = isEnd ? 1 : 0, px = 0, haveOffset = false;
    const readOffset = (o) => {
        if (typeof o === "number") { px = o; haveOffset = true; return; }
        if (o && typeof o === "object" && "value" in o) {
            if (o.unit === "percent") pct = o.value / 100; else if (o.unit === "px") { px = o.value; pct = 0; } else throw typeErr("Unsupported range offset unit");
            haveOffset = true;
            return;
        }
        const s = String(o).trim();
        const m = DIM_RE.exec(s);
        if (m && m[2] === "%") { pct = parseFloat(m[1]) / 100; haveOffset = true; }
        else if (m && m[2] === "px") { px = parseFloat(m[1]); pct = 0; haveOffset = true; }
        else if (s === "0") { pct = 0; haveOffset = true; }
        else throw typeErr("Invalid animation range offset '" + s + "'");
    };
    if (typeof value === "object" && !("value" in value)) {
        if (value.rangeName !== undefined) {
            name = String(value.rangeName);
            if (!VIEW_RANGE_NAMES.includes(name)) throw typeErr("Invalid range name '" + name + "'");
        }
        if (value.offset !== undefined) readOffset(value.offset);
    } else if (typeof value === "string") {
        const s = value.trim();
        if (s === "" || s === "normal") return null;
        for (const tok of splitTop(s, " ")) {
            if (VIEW_RANGE_NAMES.includes(tok)) name = tok;
            else readOffset(tok);
        }
    } else readOffset(value);
    if (name && !haveOffset) { pct = isEnd ? 1 : 0; px = 0; }
    return { name, pct, px };
}

class ViewTimeline extends ScrollTimeline {
    constructor(options) {
        super({ source: scrollingRoot(), axis: options && options.axis });
        if (options === undefined || options === null || typeof options !== "object") throw typeErr("ViewTimelineOptions must be an object");
        const subject = options.subject;
        if (!(subject instanceof global.Element)) throw typeErr("subject must be an Element");
        const base = TL.get(this);
        const state = {
            kind: "view", subject, axis: readAxis(options.axis), inset: options.inset,
            source: null,
            geometry() { return viewGeometry(this); },
            progress() {
                const g = this.geometry();
                if (!g) return null;
                const [s, e] = viewRange(g, "cover");
                return e === s ? (g.offset >= s ? 1 : 0) : (g.offset - s) / (e - s);
            },
            positions(range) {
                const g = this.geometry();
                if (!g) return null;
                return resolveRange(g, null, range, g.offset);
            },
        };
        void base;
        TL.set(this, state);
        parseInset(options.inset, 0); // validate eagerly
    }
    get source() {
        const s = tlState(this);
        const g = viewGeometry(s);
        return g ? nearestScroller(s.subject, isVerticalAxis(s.subject, s.axis)) : null;
    }
    get subject() { return tlState(this).subject; }
    get axis() { return tlState(this).axis; }
    get startOffset() {
        const g = tlState(this).geometry();
        return g ? pxValue(viewRange(g, "cover")[0] - 0) : null;
    }
    get endOffset() {
        const g = tlState(this).geometry();
        return g ? pxValue(viewRange(g, "cover")[1]) : null;
    }
}

function timelineIsProgress(timeline) {
    const s = timeline && TL.get(timeline);
    return !!s && s.kind !== "document";
}

// Progress (0..1, may be outside) of `timeline` for an animation range, or null when inactive.
function timelineProgressForRange(timeline, range) {
    const s = TL.get(timeline);
    const pos = s.positions(range);
    if (!pos) return null;
    const [start, end, current] = pos;
    if (end === start) return current >= start ? 1 : 0;
    return (current - start) / (end - start);
}

const documentTimelines = new WeakMap();
function documentTimeline(doc) {
    let tl = documentTimelines.get(doc);
    if (!tl) {
        tl = new DocumentTimeline();
        documentTimelines.set(doc, tl);
    }
    return tl;
}
