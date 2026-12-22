// ---- CSS value model: parse, interpolate, add/accumulate, serialize ----
//
// Value shapes:
//   {t:"num", v}                      number
//   {t:"sum", u:{unit: amount}}       length/percentage/angle/time sum (calc() when it has >1 unit)
//   {t:"color", r,g,b,a}              sRGB, 0..255 channels, alpha 0..1
//   {t:"list", items, comma}          space or comma separated list
//   {t:"transform", fns:[{n, args}]}  transform function list
//   {t:"kw", s}                       anything else (keyword, url(), var(), gradient...): discrete

const DIM_RE = new RegExp("^(" + NUM_RE + ")([a-zA-Z%]+)$");
const ANGLE_TO_DEG = { deg: 1, grad: 0.9, rad: 180 / Math.PI, turn: 360 };
const INTEGER_PROPERTIES = new Set(["z-index", "order", "column-count", "orphans", "widows"]);

function num(v) { return { t: "num", v }; }
function sum(u) { return { t: "sum", u }; }
function kw(s) { return { t: "kw", s }; }

function parseColor(text) {
    const s = text.trim().toLowerCase();
    if (s === "transparent") return { t: "color", r: 0, g: 0, b: 0, a: 0 };
    if (s in NAMED_COLORS) {
        const c = NAMED_COLORS[s];
        return { t: "color", r: c[0], g: c[1], b: c[2], a: 1 };
    }
    let m = /^#([0-9a-f]{3,8})$/.exec(s);
    if (m) {
        let h = m[1];
        if (h.length === 3 || h.length === 4) h = h.replace(/./g, (c) => c + c);
        if (h.length !== 6 && h.length !== 8) return null;
        return {
            t: "color",
            r: parseInt(h.slice(0, 2), 16),
            g: parseInt(h.slice(2, 4), 16),
            b: parseInt(h.slice(4, 6), 16),
            a: h.length === 8 ? parseInt(h.slice(6, 8), 16) / 255 : 1,
        };
    }
    m = /^(rgba?|hsla?)\((.*)\)$/.exec(s);
    if (!m) return null;
    const hsl = m[1].startsWith("hsl");
    const body = m[2].trim();
    let alpha = 1;
    const slash = body.indexOf("/");
    let parts;
    if (slash >= 0) {
        parts = splitTop(body.slice(0, slash).replace(/,/g, " "), " ");
        alpha = body.slice(slash + 1).trim();
    } else {
        parts = body.includes(",") ? splitTop(body, ",") : splitTop(body, " ");
        if (parts.length === 4) alpha = parts.pop();
    }
    if (parts.length !== 3) return null;
    const pct = (v, scale) => (v.endsWith("%") ? (parseFloat(v) / 100) * scale : parseFloat(v));
    if (typeof alpha === "string") {
        if (alpha === "none") alpha = 0;
        else {
            alpha = pct(alpha, 1);
            if (Number.isNaN(alpha)) return null;
        }
    }
    alpha = clamp01(alpha);
    if (!hsl) {
        const rgb = parts.map((p) => (p === "none" ? 0 : pct(p, 255)));
        if (rgb.some(Number.isNaN)) return null;
        return { t: "color", r: rgb[0], g: rgb[1], b: rgb[2], a: alpha };
    }
    let hue = parseAngleToken(parts[0]);
    if (hue === null) hue = parseFloat(parts[0]);
    const sat = clamp01(parseFloat(parts[1]) / 100);
    const lit = clamp01(parseFloat(parts[2]) / 100);
    if ([hue, sat, lit].some(Number.isNaN)) return null;
    const h = ((hue % 360) + 360) % 360;
    const f = (n) => {
        const k = (n + h / 30) % 12;
        const a = sat * Math.min(lit, 1 - lit);
        return (lit - a * Math.max(-1, Math.min(k - 3, 9 - k, 1))) * 255;
    };
    return { t: "color", r: f(0), g: f(8), b: f(4), a: alpha };
}

function parseAngleToken(tok) {
    const m = DIM_RE.exec(tok);
    if (m && m[2].toLowerCase() in ANGLE_TO_DEG) return parseFloat(m[1]) * ANGLE_TO_DEG[m[2].toLowerCase()];
    return null;
}

// calc() made only of sums of plain dimensions can be interpolated without layout.
function parseCalc(text) {
    const inner = /^calc\((.*)\)$/i.exec(text);
    if (!inner) return null;
    const toks = inner[1].trim().split(/\s+/);
    const u = {};
    let sign = 1;
    let expectTerm = true;
    for (const raw of toks) {
        if (!expectTerm) {
            if (raw === "+") sign = 1;
            else if (raw === "-") sign = -1;
            else return null;
            expectTerm = true;
            continue;
        }
        const m = DIM_RE.exec(raw);
        if (!m) return null;
        const unit = m[2].toLowerCase();
        u[unit] = (u[unit] || 0) + sign * parseFloat(m[1]);
        expectTerm = false;
    }
    return expectTerm ? null : sum(u);
}

function parseToken(tok) {
    if (NUMBER_ONLY.test(tok)) return num(parseFloat(tok));
    const m = DIM_RE.exec(tok);
    if (m) {
        let unit = m[2].toLowerCase();
        let amount = parseFloat(m[1]);
        if (unit in ANGLE_TO_DEG) { amount *= ANGLE_TO_DEG[unit]; unit = "deg"; }
        else if (unit === "s") { amount *= 1000; unit = "ms"; }
        return sum({ [unit]: amount });
    }
    if (/^calc\(/i.test(tok)) { const c = parseCalc(tok); if (c) return c; }
    const c = parseColor(tok);
    if (c) return c;
    return kw(tok);
}

function parseSpaceList(text) {
    const toks = splitTop(text, " ");
    if (toks.length === 1) return parseToken(toks[0]);
    return { t: "list", items: toks.map(parseToken), comma: false };
}

// ---- transform ----
const TRANSFORM_FNS = {
    translate: { min: 1, max: 2, kind: "len" }, translatex: { min: 1, max: 1, kind: "len" },
    translatey: { min: 1, max: 1, kind: "len" }, scale: { min: 1, max: 2, kind: "num" },
    scalex: { min: 1, max: 1, kind: "num" }, scaley: { min: 1, max: 1, kind: "num" },
    rotate: { min: 1, max: 1, kind: "ang" }, rotatez: { min: 1, max: 1, kind: "ang" },
    skew: { min: 1, max: 2, kind: "ang" }, skewx: { min: 1, max: 1, kind: "ang" },
    skewy: { min: 1, max: 1, kind: "ang" }, matrix: { min: 6, max: 6, kind: "num" },
};
const ZERO = () => num(0);

function parseTransform(text) {
    const s = text.trim();
    if (s.toLowerCase() === "none") return { t: "transform", fns: [] };
    const fns = [];
    for (const tok of splitTop(s, " ")) {
        const m = /^([a-zA-Z0-9]+)\((.*)\)$/.exec(tok);
        if (!m) return null;
        const name = m[1].toLowerCase();
        const spec = TRANSFORM_FNS[name];
        if (!spec) return null; // 3D and perspective functions are not interpolated
        const raw = splitTop(m[2], ",");
        if (raw.length < spec.min || raw.length > spec.max) return null;
        const args = [];
        for (const a of raw) {
            if (spec.kind === "ang") {
                const deg = a === "0" ? 0 : parseAngleToken(a);
                if (deg === null) return null;
                args.push(num(deg));
            } else if (spec.kind === "num") {
                if (!NUMBER_ONLY.test(a)) return null;
                args.push(num(parseFloat(a)));
            } else {
                const v = parseToken(a);
                if (v.t !== "num" && v.t !== "sum") return null;
                args.push(v);
            }
        }
        // Canonical primitives: translate(x,y) scale(x,y) rotate(a) skew(x,y) matrix(6)
        let canon, cargs;
        switch (name) {
            case "translate": canon = "translate"; cargs = [args[0], args[1] || ZERO()]; break;
            case "translatex": canon = "translate"; cargs = [args[0], ZERO()]; break;
            case "translatey": canon = "translate"; cargs = [ZERO(), args[0]]; break;
            case "scale": canon = "scale"; cargs = [args[0], args[1] || args[0]]; break;
            case "scalex": canon = "scale"; cargs = [args[0], num(1)]; break;
            case "scaley": canon = "scale"; cargs = [num(1), args[0]]; break;
            case "rotate": case "rotatez": canon = "rotate"; cargs = [args[0]]; break;
            case "skew": canon = "skew"; cargs = [args[0], args[1] || ZERO()]; break;
            case "skewx": canon = "skew"; cargs = [args[0], ZERO()]; break;
            case "skewy": canon = "skew"; cargs = [ZERO(), args[0]]; break;
            default: canon = "matrix"; cargs = args;
        }
        fns.push({ n: canon, args: cargs });
    }
    return { t: "transform", fns };
}

function parseValue(prop, text) {
    const s = String(text).trim();
    if (prop === "transform") {
        const t = parseTransform(s);
        return t || kw(s);
    }
    if (/^(inherit|initial|unset|revert|revert-layer|currentcolor)$/i.test(s)) return kw(s);
    const commas = splitTop(s, ",");
    if (commas.length > 1) return { t: "list", items: commas.map(parseSpaceList), comma: true };
    return parseSpaceList(s);
}

// ---- serialization ----
function serializeSum(u) {
    const all = Object.keys(u);
    const keys = all.filter((k) => u[k] !== 0);
    if (keys.length === 0) return all.length ? "0" + all[0] : "0px";
    if (keys.length === 1) return trimNum(u[keys[0]]) + keys[0];
    let out = "calc(";
    keys.forEach((k, i) => {
        const v = u[k];
        if (i === 0) out += trimNum(v) + k;
        else out += (v < 0 ? " - " : " + ") + trimNum(Math.abs(v)) + k;
    });
    return out + ")";
}
function serializeColor(c) {
    const ch = (v) => Math.max(0, Math.min(255, Math.round(v)));
    const a = clamp01(c.a);
    if (a >= 1) return "rgb(" + ch(c.r) + ", " + ch(c.g) + ", " + ch(c.b) + ")";
    return "rgba(" + ch(c.r) + ", " + ch(c.g) + ", " + ch(c.b) + ", " + trimNum(a) + ")";
}
function serializeArg(a) {
    return a.t === "num" ? trimNum(a.v) : serializeSum(a.u);
}
function serializeValue(v, prop) {
    switch (v.t) {
        case "num": return trimNum(INTEGER_PROPERTIES.has(prop) ? Math.round(v.v) : v.v);
        case "sum": return serializeSum(v.u);
        case "color": return serializeColor(v);
        case "kw": return v.s;
        case "list": return v.items.map((i) => serializeValue(i, prop)).join(v.comma ? ", " : " ");
        case "transform":
            if (v.fns.length === 0) return "none";
            return v.fns.map((f) => {
                if (f.n === "rotate") return "rotate(" + trimNum(f.args[0].v) + "deg)";
                if (f.n === "skew") return "skew(" + trimNum(f.args[0].v) + "deg, " + trimNum(f.args[1].v) + "deg)";
                return f.n + "(" + f.args.map(serializeArg).join(", ") + ")";
            }).join(" ");
    }
    return "";
}

// ---- interpolation ----
function sumOf(v) {
    if (v.t === "sum") return v.u;
    if (v.t === "num" && v.v === 0) return {};
    return null;
}
function lerpSum(a, b, t) {
    const out = {};
    for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) out[k] = lerp(a[k] || 0, b[k] || 0, t);
    return out;
}
function addSum(a, b) {
    const out = {};
    for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) out[k] = (a[k] || 0) + (b[k] || 0);
    return out;
}
function lerpColor(a, b, t) {
    const pa = a.a, pb = b.a;
    const alpha = lerp(pa, pb, t);
    if (alpha <= 0) return { t: "color", r: 0, g: 0, b: 0, a: 0 };
    const ch = (x, y) => lerp(x * pa, y * pb, t) / alpha;
    return { t: "color", r: ch(a.r, b.r), g: ch(a.g, b.g), b: ch(a.b, b.b), a: clamp01(alpha) };
}

function identityArgs(name) {
    switch (name) {
        case "translate": case "skew": return [num(0), num(0)];
        case "scale": return [num(1), num(1)];
        case "rotate": return [num(0)];
        default: return [num(1), num(0), num(0), num(1), num(0), num(0)];
    }
}
function lerpArg(a, b, t) {
    if (a.t === "num" && b.t === "num") return num(lerp(a.v, b.v, t));
    const sa = sumOf(a), sb = sumOf(b);
    if (sa && sb) return sum(lerpSum(sa, sb, t));
    return null;
}
function fnToMatrix(f) {
    const px = (a) => {
        if (a.t === "num") return a.v;
        const keys = Object.keys(a.u).filter((k) => a.u[k] !== 0);
        if (keys.length === 0) return 0;
        if (keys.length === 1 && keys[0] === "px") return a.u.px;
        return null;
    };
    const a = f.args;
    switch (f.n) {
        case "translate": { const x = px(a[0]), y = px(a[1]); return x === null || y === null ? null : [1, 0, 0, 1, x, y]; }
        case "scale": return [a[0].v, 0, 0, a[1].v, 0, 0];
        case "rotate": { const r = (a[0].v * Math.PI) / 180; return [Math.cos(r), Math.sin(r), -Math.sin(r), Math.cos(r), 0, 0]; }
        case "skew": return [1, Math.tan((a[1].v * Math.PI) / 180), Math.tan((a[0].v * Math.PI) / 180), 1, 0, 0];
        default: return a.map((x) => x.v);
    }
}
function mulMatrix(m, n) {
    return [
        m[0] * n[0] + m[2] * n[1], m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3], m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4], m[1] * n[4] + m[3] * n[5] + m[5],
    ];
}
// M = T(tx,ty) * R(angle) * K(k) * S(sx,sy); K shears the second column along the first.
function decompose2d(m) {
    const [a, b, c, d, e, f] = m;
    const sx = Math.hypot(a, b);
    if (sx === 0) return null;
    const ux = a / sx, uy = b / sx;
    const det = a * d - b * c;
    const p = c * ux + d * uy;
    const wx = c - p * ux, wy = d - p * uy;
    let sy = Math.hypot(wx, wy);
    if (sy === 0) return null;
    if (det < 0) sy = -sy;
    return { tx: e, ty: f, sx, sy, k: p / sy, angle: Math.atan2(b, a) };
}
function recompose2d(D) {
    const cos = Math.cos(D.angle), sin = Math.sin(D.angle);
    return [
        D.sx * cos, D.sx * sin,
        D.sy * (D.k * cos - sin), D.sy * (D.k * sin + cos),
        D.tx, D.ty,
    ];
}
function transformToMatrix(fns) {
    let m = [1, 0, 0, 1, 0, 0];
    for (const f of fns) {
        const fm = fnToMatrix(f);
        if (!fm) return null;
        m = mulMatrix(m, fm);
    }
    return m;
}
function matrixFn(m) {
    return { n: "matrix", args: m.map(num) };
}
function lerpDecomposed(a, b, t) {
    let from = a.angle, to = b.angle;
    if (Math.abs(to - from) > Math.PI) {
        if (to > from) from += 2 * Math.PI; else to += 2 * Math.PI;
    }
    return {
        tx: lerp(a.tx, b.tx, t), ty: lerp(a.ty, b.ty, t),
        sx: lerp(a.sx, b.sx, t), sy: lerp(a.sy, b.sy, t),
        k: lerp(a.k, b.k, t), angle: lerp(from, to, t),
    };
}
function interpolateTransform(a, b, t) {
    let la = a.fns, lb = b.fns;
    if (la.length === 0) la = lb.map((f) => ({ n: f.n, args: identityArgs(f.n) }));
    if (lb.length === 0) lb = la.map((f) => ({ n: f.n, args: identityArgs(f.n) }));
    const shared = Math.min(la.length, lb.length);
    let prefixMatches = true;
    for (let i = 0; i < shared; i++) if (la[i].n !== lb[i].n) prefixMatches = false;
    if (prefixMatches) {
        const out = [];
        for (let i = 0; i < Math.max(la.length, lb.length); i++) {
            const fa = la[i] || { n: lb[i].n, args: identityArgs(lb[i].n) };
            const fb = lb[i] || { n: la[i].n, args: identityArgs(la[i].n) };
            if (fa.n === "matrix") {
                const da = decompose2d(fa.args.map((x) => x.v)), db = decompose2d(fb.args.map((x) => x.v));
                if (!da || !db) return null;
                out.push(matrixFn(recompose2d(lerpDecomposed(da, db, t))));
                continue;
            }
            const args = [];
            for (let j = 0; j < fa.args.length; j++) {
                const v = lerpArg(fa.args[j], fb.args[j], t);
                if (!v) return null;
                args.push(v);
            }
            out.push({ n: fa.n, args });
        }
        return { t: "transform", fns: out };
    }
    const ma = transformToMatrix(la), mb = transformToMatrix(lb);
    if (!ma || !mb) return null;
    const da = decompose2d(ma), db = decompose2d(mb);
    if (!da || !db) return null;
    return { t: "transform", fns: [matrixFn(recompose2d(lerpDecomposed(da, db, t)))] };
}

function discrete(a, b, t) {
    return t < 0.5 ? a : b;
}

// Interpolate `a` -> `b` at `t` (t may be outside 0..1 for extrapolation).
function interpolateValues(a, b, t) {
    if (a.t === "num" && b.t === "num") return num(lerp(a.v, b.v, t));
    if (a.t === "color" && b.t === "color") return lerpColor(a, b, t);
    if (a.t === "transform" && b.t === "transform") return interpolateTransform(a, b, t) || discrete(a, b, t);
    if ((a.t === "sum" || a.t === "num") && (b.t === "sum" || b.t === "num")) {
        const sa = sumOf(a), sb = sumOf(b);
        if (sa && sb) return sum(lerpSum(sa, sb, t));
    }
    if (a.t === "list" && b.t === "list" && a.items.length === b.items.length && a.comma === b.comma) {
        const items = [];
        for (let i = 0; i < a.items.length; i++) {
            const x = a.items[i], y = b.items[i];
            if (x.t === "kw" || y.t === "kw") {
                const same = x.t === "kw" && y.t === "kw" && x.s.toLowerCase() === y.s.toLowerCase();
                if (!same) return discrete(a, b, t);
                items.push(x);
            } else items.push(interpolateValues(x, y, t));
        }
        return { t: "list", items, comma: a.comma };
    }
    return discrete(a, b, t);
}

// Composite `b` on top of `a` (composite: add / accumulate). Falls back to `b`.
function addValues(a, b, accumulate) {
    if (a.t === "num" && b.t === "num") return num(a.v + b.v);
    if (a.t === "color" && b.t === "color") {
        const alpha = Math.min(1, a.a + b.a);
        if (alpha <= 0) return a;
        const ch = (x, y) => Math.min(255, (x * a.a + y * b.a) / alpha);
        return { t: "color", r: ch(a.r, b.r), g: ch(a.g, b.g), b: ch(a.b, b.b), a: alpha };
    }
    if ((a.t === "sum" || a.t === "num") && (b.t === "sum" || b.t === "num")) {
        const sa = sumOf(a), sb = sumOf(b);
        if (sa && sb) return sum(addSum(sa, sb));
    }
    if (a.t === "transform" && b.t === "transform") {
        if (accumulate && a.fns.length === b.fns.length && a.fns.every((f, i) => f.n === b.fns[i].n)) {
            const fns = a.fns.map((f, i) => {
                const g = b.fns[i];
                if (f.n === "matrix") return null;
                const args = f.args.map((x, j) => {
                    const y = g.args[j];
                    if (f.n === "scale") return x.t === "num" && y.t === "num" ? num(x.v + y.v - 1) : null;
                    if (x.t === "num" && y.t === "num") return num(x.v + y.v);
                    const sx = sumOf(x), sy = sumOf(y);
                    return sx && sy ? sum(addSum(sx, sy)) : null;
                });
                return args.every(Boolean) ? { n: f.n, args } : null;
            });
            if (fns.every(Boolean)) return { t: "transform", fns };
        }
        return { t: "transform", fns: a.fns.concat(b.fns) };
    }
    if (a.t === "list" && b.t === "list" && a.items.length === b.items.length && a.comma === b.comma) {
        return { t: "list", items: a.items.map((x, i) => addValues(x, b.items[i], accumulate)), comma: a.comma };
    }
    return b;
}

// `last` composed with itself `count` times (iteration composite: accumulate).
function repeatAccumulate(last, count) {
    let acc = null;
    for (let i = 0; i < count; i++) acc = acc ? addValues(acc, last, true) : last;
    return acc;
}
