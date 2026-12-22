// ---- Applying effect stacks to elements ----
//
// Each frame the effect stack of every (element, property) is sampled in composite order
// (script animations by creation order) and written as an inline declaration. The element's
// own inline value is remembered at first write and restored when the property stops being
// animated. A style-engine animation cascade level would avoid touching the inline style at
// all; see the hooks listed in the Aries integration notes.

const applied = new Map(); // element -> Map(property -> entry)

function inlineStyleOf(el) {
    return el.style || null;
}

function beginEntry(el, prop) {
    const style = inlineStyleOf(el);
    return {
        orig: style ? style.getPropertyValue(prop) : "",
        pri: style ? style.getPropertyPriority(prop) : "",
        written: false, last: null, base: null,
    };
}

function restoreEntry(el, prop, entry) {
    const style = inlineStyleOf(el);
    if (!style || !entry.written) return;
    if (entry.orig) style.setProperty(prop, entry.orig, entry.pri);
    else style.removeProperty(prop);
    entry.written = false;
    entry.last = null;
}

// The value of `prop` without our override, as a parsed value (cached for the entry).
function underlyingValue(el, prop, entry) {
    if (entry && entry.base) return entry.base;
    const style = inlineStyleOf(el);
    let text = "";
    try {
        if (entry && entry.written && style) {
            const cur = style.getPropertyValue(prop), pri = style.getPropertyPriority(prop);
            restoreEntry(el, prop, entry);
            text = getComputed(el).getPropertyValue(prop);
            style.setProperty(prop, cur, pri);
            entry.written = true;
        } else {
            text = getComputed(el).getPropertyValue(prop);
        }
    } catch (_) { text = ""; }
    const parsed = parseValue(prop, text || "");
    if (entry) entry.base = parsed;
    return parsed;
}

function applyEffects() {
    const want = new Map(); // element -> Map(property -> [effect state])
    for (const a of live) {
        const st = AN.get(a);
        if (!st || st.css || st.replaceState === "removed") continue;
        const fx = effectOf(st);
        if (!fx || !fx.target || fx.pseudo || !effectIsInEffect(fx)) continue;
        let props = want.get(fx.target);
        if (!props) want.set(fx.target, (props = new Map()));
        for (const prop of fx.propFrames.keys()) {
            if (!props.has(prop)) props.set(prop, []);
            props.get(prop).push(fx);
        }
    }
    for (const [el, props] of want) {
        let entries = applied.get(el);
        if (!entries) applied.set(el, (entries = new Map()));
        const style = inlineStyleOf(el);
        if (!style) continue;
        for (const [prop, list] of props) {
            list.sort((x, y) => AN.get(x.animation).seq - AN.get(y.animation).seq);
            let entry = entries.get(prop);
            if (!entry) entries.set(prop, (entry = beginEntry(el, prop)));
            let result = null;
            for (const fx of list) {
                const underlying = () => result || underlyingValue(el, prop, entry);
                const v = effectSampleProperty(fx, prop, underlying);
                if (v) result = v;
            }
            if (!result) continue;
            const text = serializeValue(result, prop);
            if (entry.last !== text) {
                style.setProperty(prop, text);
                entry.last = text;
                entry.written = true;
            }
        }
    }
    // Properties that no live effect touches any more go back to their own value.
    for (const [el, entries] of applied) {
        const props = want.get(el);
        for (const [prop, entry] of entries) {
            if (props && props.has(prop)) continue;
            restoreEntry(el, prop, entry);
            entries.delete(prop);
        }
        if (entries.size === 0) applied.delete(el);
    }
}

function releaseTarget(_el, _animation) {
    applyDirty = true;
    requestTick();
}

// animation.commitStyles(): write the current effect values as the element's own inline style.
function commitEffectStyles(fx, animation) {
    const el = fx.target;
    const style = inlineStyleOf(el);
    if (!style) return;
    const entries = applied.get(el);
    for (const prop of fx.propFrames.keys()) {
        const entry = entries && entries.get(prop);
        const v = effectSampleProperty(fx, prop, () => underlyingValue(el, prop, entry || null));
        if (!v) continue;
        const text = serializeValue(v, prop);
        if (entry) {
            entry.orig = text;
            entry.pri = "";
            if (entry.written) { style.setProperty(prop, text); entry.last = text; }
        } else style.setProperty(prop, text);
    }
    void animation;
}
