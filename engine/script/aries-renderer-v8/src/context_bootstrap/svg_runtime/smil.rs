//! SVG SMIL animation in the page runtime.
//!
//! The timing, interpolation and composition live in `aries_svg_dom::smil`
//! (DOM free). This file is the host side:
//!
//! * finds `<animate>`, `<set>`, `<animateTransform>` and `<animateMotion>`
//!   in the document and keeps one `SmilEngine` per outermost `<svg>`,
//! * advances the engines once per rendering opportunity
//!   (`tick_smil_animations`, called next to the CSS animation tick) and writes
//!   the animated values to the target attributes through the same attribute
//!   mutation path as `setAttributeNS`. The retained layout then re-solves
//!   only the affected inline `<svg>` (see `refresh_inline_svgs`), never the
//!   whole page,
//! * implements `beginElement()`, `endElement()`, `getStartTime()`,
//!   `getCurrentTime()`, `getSimpleDuration()` and the `SVGSVGElement` timing
//!   controls,
//! * feeds DOM events (`click`, ...) to `begin="x.click"` style timing and
//!   dispatches `beginEvent` / `endEvent` / `repeatEvent`.
//!
//! State is kept per page host in a thread local keyed by the host address,
//! because the page runtime is single threaded. `release_smil_state` drops it.

use std::{cell::RefCell, collections::HashMap};

use aries_svg_dom::smil::{AnimationKind, AnimationSpec, SmilEngine, SmilEventKind};
use aries_webapi_declare::WebApiFunctionTemplate;

use crate::{
    dom::native::DomHost,
    document_runtime::DomHandle,
    native_bridge::{
        PageScriptHost,
        document::SVG_NS,
        element::{construct_simple_event, dispatch_public_event},
        node_runtime_and_handle_from_object_or_detached, throw_dom_exception,
    },
    util::v8str,
    web_api_interfaces, webidl,
};

const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// Animation element names handled by the engine.
const ANIMATION_NAMES: [&str; 4] = ["animate", "set", "animateTransform", "animateMotion"];

/// The value an animation wrote into a target attribute, and the value the
/// attribute had before (restored when the animation stops applying).
struct Override {
    base: Option<String>,
    written: Option<String>,
}

struct RootEngine {
    engine: SmilEngine<DomHandle>,
    /// Debug text of the spec each registered animation was built from, so a
    /// resync only restarts animations whose attributes changed.
    fingerprints: HashMap<DomHandle, String>,
}

#[derive(Default)]
struct SmilState {
    engines: HashMap<DomHandle, RootEngine>,
    /// Animation element -> outermost `<svg>` that owns its timeline.
    animation_root: HashMap<DomHandle, DomHandle>,
    overrides: HashMap<(DomHandle, String), Override>,
    synced_version: Option<u64>,
    last_clock: Option<f64>,
}

thread_local! {
    static STATES: RefCell<HashMap<usize, SmilState>> = RefCell::new(HashMap::new());
}

fn state_key(runtime: &PageScriptHost) -> usize {
    runtime as *const PageScriptHost as usize
}

fn with_state<R>(runtime: &PageScriptHost, f: impl FnOnce(&mut SmilState) -> R) -> R {
    STATES.with(|states| {
        let mut states = states.borrow_mut();
        f(states.entry(state_key(runtime)).or_default())
    })
}

/// Drops the SMIL state of a page host that is going away.
pub(crate) fn release_smil_state(runtime: &PageScriptHost) {
    STATES.with(|states| {
        states.borrow_mut().remove(&state_key(runtime));
    });
}

// ---- DOM helpers ---------------------------------------------------------

fn split_attribute(attribute: &str) -> (Option<&'static str>, Option<&'static str>, &str) {
    match attribute.strip_prefix("xlink:") {
        Some(local) => (Some(XLINK_NS), Some("xlink"), local),
        None => (None, None, attribute),
    }
}

fn read_attribute(dom: &DomHost, handle: DomHandle, attribute: &str) -> Option<String> {
    let (namespace, _, local) = split_attribute(attribute);
    dom.get_attribute_ns(handle, namespace, local)
}

fn is_svg_element(dom: &DomHost, handle: DomHandle, local_name: &str) -> bool {
    dom.node(handle)
        .is_some_and(|node| node.namespace() == Some(SVG_NS) && node.local_name() == Some(local_name))
}

/// The outermost `<svg>` containing `handle` (or `handle` itself).
fn outermost_svg(dom: &DomHost, handle: DomHandle) -> Option<DomHandle> {
    let mut root = None;
    let mut current = Some(handle);
    while let Some(node) = current {
        if is_svg_element(dom, node, "svg") {
            root = Some(node);
        }
        current = dom.parent_node(node);
    }
    root
}

/// Path data of the element an `<mpath>` child points at.
fn mpath_data(dom: &DomHost, animation: DomHandle) -> Option<String> {
    for child in dom.child_handles(animation) {
        if !is_svg_element(dom, child, "mpath") {
            continue;
        }
        let href = dom
            .get_attribute_ns(child, None, "href")
            .or_else(|| dom.get_attribute_ns(child, Some(XLINK_NS), "href"))?;
        let id = href.strip_prefix('#')?;
        let id = percent_encoding::percent_decode_str(id).decode_utf8_lossy();
        let root = dom.root_node_handle(child)?;
        let path = dom.element_handle_by_id_in_subtree(root, &id)?;
        return dom.get_attribute_ns(path, None, "d");
    }
    None
}

/// Every animation element of the main document in tree order.
fn collect_animation_elements(runtime: &PageScriptHost) -> Vec<DomHandle> {
    let dom = runtime.dom_host();
    let document = runtime.document_handle();
    let mut found = Vec::new();
    for name in ANIMATION_NAMES {
        found.extend(dom.elements_by_tag_name_ns(document, Some(SVG_NS), name, false));
    }
    // DOCUMENT_POSITION_FOLLOWING (4) means the other node comes later.
    found.sort_by(|&a, &b| {
        let relation = dom
            .node(a)
            .map_or(0, |node| node.compare_document_position(dom.dom(), b));
        if relation & 4 != 0 {
            std::cmp::Ordering::Less
        } else if relation & 2 != 0 {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    found
}

// ---- state ---------------------------------------------------------------

impl SmilState {
    /// Moves every engine clock forward by the wall time since the last call.
    fn advance_clock(&mut self) {
        let now = aries_time::monotonic_timestamp_seconds();
        if let Some(last) = self.last_clock {
            let delta = now - last;
            if delta > 0.0 {
                for root in self.engines.values_mut() {
                    root.engine.advance(delta);
                }
            }
        }
        self.last_clock = Some(now);
    }

    /// Registers new animation elements, restarts changed ones and removes
    /// the ones that left the document. Cheap when nothing changed.
    fn sync(&mut self, runtime: &PageScriptHost) {
        let dom = runtime.dom_host();
        let version = dom.dom_version();
        if self.synced_version == Some(version) {
            return;
        }
        self.synced_version = Some(version);

        let mut seen: HashMap<DomHandle, DomHandle> = HashMap::new();
        for handle in collect_animation_elements(runtime) {
            if !dom.is_connected(handle) {
                continue;
            }
            let Some(root) = outermost_svg(dom, handle) else {
                continue;
            };
            let Some(kind) = dom
                .node(handle)
                .and_then(|node| node.local_name())
                .and_then(AnimationKind::from_local_name)
            else {
                continue;
            };
            seen.insert(handle, root);
            let target = super::animation::target_element(runtime, handle);
            let id = dom.get_attribute_ns(handle, None, "id").filter(|id| !id.is_empty());
            let mpath = (kind == AnimationKind::AnimateMotion).then(|| mpath_data(dom, handle)).flatten();
            let get = |name: &str| dom.get_attribute_ns(handle, None, name);
            let spec = AnimationSpec::from_attributes(kind, &get, mpath);
            let fingerprint = format!("{spec:?}|{target:?}|{id:?}");

            // The animation moved to another timeline: take it out of the old one.
            if let Some(previous) = self.animation_root.get(&handle).copied()
                && previous != root
                && let Some(old) = self.engines.get_mut(&previous)
            {
                old.engine.remove_animation(handle);
                old.fingerprints.remove(&handle);
            }
            let entry = self.engines.entry(root).or_insert_with(|| RootEngine {
                engine: SmilEngine::new(),
                fingerprints: HashMap::new(),
            });
            if entry.fingerprints.get(&handle) != Some(&fingerprint) {
                entry.engine.upsert_animation(handle, target, id, spec);
                entry.fingerprints.insert(handle, fingerprint);
            }
        }

        // Animations that disappeared (removed or disconnected).
        for (root, entry) in &mut self.engines {
            let gone: Vec<DomHandle> = entry
                .fingerprints
                .keys()
                .copied()
                .filter(|handle| seen.get(handle) != Some(root))
                .collect();
            for handle in gone {
                entry.engine.remove_animation(handle);
                entry.fingerprints.remove(&handle);
            }
        }
        self.animation_root = seen;
    }

    /// Advances, settles and evaluates every timeline. Pure data: the caller
    /// applies the result to the DOM without holding the state borrow.
    fn collect(&mut self, runtime: &PageScriptHost) -> Collected {
        self.advance_clock();
        self.sync(runtime);
        let dom = runtime.dom_host();
        let mut out = Collected::default();
        let overrides = &self.overrides;
        for entry in self.engines.values_mut() {
            let base = |target: DomHandle, attribute: &str| base_value(dom, overrides, target, attribute);
            let evaluation = entry.engine.evaluate(&base);
            out.changes.extend(evaluation.changes);
            out.events
                .extend(evaluation.events.iter().map(|event| (event.animation, event.kind)));
            if !entry.engine.paused() && (evaluation.active || evaluation.next_begin.is_some()) {
                out.needs_frames = true;
            }
        }
        // Engines without animations that are not holding a paused clock go.
        self.engines
            .retain(|_, entry| !entry.engine.is_empty() || entry.engine.paused());
        out
    }
}

#[derive(Default)]
struct Collected {
    changes: Vec<aries_svg_dom::smil::AttrChange<DomHandle>>,
    events: Vec<(DomHandle, SmilEventKind)>,
    needs_frames: bool,
}

/// The un-animated value of an attribute. If the page itself changed the
/// attribute since the animation last wrote it, that new value is the base.
fn base_value(
    dom: &DomHost,
    overrides: &HashMap<(DomHandle, String), Override>,
    target: DomHandle,
    attribute: &str,
) -> Option<String> {
    let current = read_attribute(dom, target, attribute);
    match overrides.get(&(target, attribute.to_owned())) {
        Some(entry) if entry.written == current => entry.base.clone(),
        _ => current,
    }
}

// ---- frame tick --------------------------------------------------------------

pub(crate) struct SmilTick {
    /// `beginEvent` / `endEvent` / `repeatEvent` to dispatch after layout.
    pub events: Vec<(DomHandle, SmilEventKind)>,
    /// Some animation is running or waiting to begin: ask for another frame.
    pub needs_frames: bool,
}

/// Advances SMIL animations for one rendering opportunity. Call it before the
/// layout phase, next to the CSS animation tick.
pub(crate) fn tick_smil_animations(
    scope: &mut v8::PinScope<'_, '_>,
    host_ptr: *mut PageScriptHost,
) -> SmilTick {
    let runtime = unsafe { &*host_ptr };
    let has_state = STATES.with(|states| states.borrow().contains_key(&state_key(runtime)));
    if !has_state && !document_has_animation_elements(runtime) {
        return SmilTick {
            events: Vec::new(),
            needs_frames: false,
        };
    }
    let collected = with_state(runtime, |state| state.collect(runtime));
    for change in collected.changes {
        apply_change(scope, host_ptr, change.target, &change.attribute, change.value);
    }
    // Our own writes are not author changes: no resync for them.
    with_state(runtime, |state| {
        state.synced_version = Some(runtime.dom_host().dom_version());
    });
    SmilTick {
        events: collected.events,
        needs_frames: collected.needs_frames,
    }
}

fn document_has_animation_elements(runtime: &PageScriptHost) -> bool {
    let dom = runtime.dom_host();
    let document = runtime.document_handle();
    ANIMATION_NAMES.iter().any(|name| {
        !dom.elements_by_tag_name_ns(document, Some(SVG_NS), name, false)
            .is_empty()
    })
}

fn apply_change(
    scope: &mut v8::PinScope<'_, '_>,
    host_ptr: *mut PageScriptHost,
    target: DomHandle,
    attribute: &str,
    value: Option<String>,
) {
    let (namespace, prefix, local) = split_attribute(attribute);
    let current = {
        let runtime = unsafe { &*host_ptr };
        if runtime.dom_host().node(target).is_none() {
            return;
        }
        read_attribute(runtime.dom_host(), target, attribute)
    };
    let slot = (target, attribute.to_owned());
    match value {
        Some(value) => {
            let runtime = unsafe { &*host_ptr };
            with_state(runtime, |state| {
                let entry = state.overrides.entry(slot).or_insert_with(|| Override {
                    base: current.clone(),
                    written: None,
                });
                if entry.written != current {
                    // The page changed the attribute itself: that is the new base.
                    entry.base = current.clone();
                }
                entry.written = Some(value.clone());
            });
            if current.as_deref() != Some(value.as_str()) {
                unsafe { &mut *host_ptr }.set_attribute_ns_appending_to_current_reaction_queue(
                    scope, host_ptr, target, namespace, prefix, local, attribute, &value,
                );
            }
        }
        None => {
            let runtime = unsafe { &*host_ptr };
            let Some(entry) = with_state(runtime, |state| state.overrides.remove(&slot)) else {
                return;
            };
            if entry.written != current {
                // The page owns the attribute now; leave it alone.
                return;
            }
            match entry.base {
                Some(base) => {
                    unsafe { &mut *host_ptr }.set_attribute_ns_appending_to_current_reaction_queue(
                        scope, host_ptr, target, namespace, prefix, local, attribute, &base,
                    );
                }
                None => {
                    unsafe { &mut *host_ptr }.remove_attribute_appending_to_current_reaction_queue(
                        scope, host_ptr, target, attribute,
                    );
                }
            }
        }
    }
}

/// Dispatches `beginEvent`, `endEvent` and `repeatEvent` (TimeEvent shape:
/// `detail` is the repeat number). Runs after layout, like CSS animation events.
pub(crate) fn dispatch_smil_events(
    scope: &mut v8::PinScope<'_, '_>,
    host_ptr: *mut PageScriptHost,
    events: Vec<(DomHandle, SmilEventKind)>,
) {
    for (animation, kind) in events {
        let runtime = unsafe { &*host_ptr };
        if !runtime
            .dom_host()
            .node(animation)
            .is_some_and(|node| node.is_connected())
        {
            continue;
        }
        let (name, detail) = match kind {
            SmilEventKind::Begin => ("beginEvent", 0),
            SmilEventKind::End => ("endEvent", 0),
            SmilEventKind::Repeat(count) => ("repeatEvent", count),
        };
        let Some(event) = construct_simple_event(scope, name, false, false, false) else {
            continue;
        };
        let detail = v8::Number::new(scope, f64::from(detail));
        let key = v8str(scope, "detail");
        let _ = event.set(scope, key.into(), detail.into());
        let _ = dispatch_public_event(scope, host_ptr, animation, event);
    }
}

/// Hook for the DOM event dispatcher: lets `begin="id.click"` and similar
/// timing react to events on `target` (and, for bubbling events, its ancestors).
pub(crate) fn smil_note_dom_event(
    scope: &mut v8::PinScope<'_, '_>,
    host_ptr: *mut PageScriptHost,
    target: DomHandle,
    event: v8::Local<'_, v8::Object>,
) {
    let runtime = unsafe { &*host_ptr };
    let has_engines = STATES.with(|states| {
        states
            .borrow()
            .get(&state_key(runtime))
            .is_some_and(|state| !state.engines.is_empty())
    });
    if !has_engines {
        return;
    }
    let type_key = v8str(scope, "type");
    let Some(event_type) = event
        .get(scope, type_key.into())
        .map(|value| value.to_rust_string_lossy(scope))
    else {
        return;
    };
    let bubbles_key = v8str(scope, "bubbles");
    let bubbles = event
        .get(scope, bubbles_key.into())
        .is_some_and(|value| value.boolean_value(scope));
    let dom = runtime.dom_host();
    let mut chain = vec![target];
    if bubbles {
        let mut current = dom.parent_node(target);
        while let Some(node) = current {
            chain.push(node);
            current = dom.parent_node(node);
        }
    }
    let mut fired = false;
    with_state(runtime, |state| {
        state.advance_clock();
        state.sync(runtime);
        for node in chain {
            let id = dom.get_attribute_ns(node, None, "id");
            for entry in state.engines.values_mut() {
                if entry.engine.listens_for(node, id.as_deref(), &event_type) {
                    fired |= entry.engine.fire_event(node, id.as_deref(), &event_type);
                }
            }
        }
    });
    if fired {
        runtime.request_realtime_rendering_opportunity();
    }
}

/// Hook for `getAttribute()` and `baseVal` reads: the value an attribute has
/// without SMIL animation, when an animation currently overrides it.
/// `None` means the attribute is not animated (read the DOM as usual).
pub(crate) fn smil_base_attribute(
    runtime: &PageScriptHost,
    handle: DomHandle,
    attribute: &str,
) -> Option<Option<String>> {
    STATES.with(|states| {
        let states = states.borrow();
        let state = states.get(&state_key(runtime))?;
        let entry = state.overrides.get(&(handle, attribute.to_owned()))?;
        let current = read_attribute(runtime.dom_host(), handle, attribute);
        (entry.written == current).then(|| entry.base.clone())
    })
}

// ---- timing API ------------------------------------------------------------------

/// Runs `f` on the engine owning `animation`'s timeline after bringing the
/// engine up to date. `None` when the element is not an animation in a
/// document timeline (detached).
fn with_animation_engine<R>(
    runtime: &PageScriptHost,
    animation: DomHandle,
    f: impl FnOnce(&mut SmilEngine<DomHandle>) -> R,
) -> Option<R> {
    let result = with_state(runtime, |state| {
        state.advance_clock();
        state.sync(runtime);
        let root = *state.animation_root.get(&animation)?;
        let entry = state.engines.get_mut(&root)?;
        Some(f(&mut entry.engine))
    });
    // Script calls change timing: make sure a frame follows.
    runtime.request_realtime_rendering_opportunity();
    result
}

fn with_root_engine<R>(
    runtime: &PageScriptHost,
    svg: DomHandle,
    f: impl FnOnce(&mut SmilEngine<DomHandle>) -> R,
) -> Option<R> {
    let root = outermost_svg(runtime.dom_host(), svg)?;
    let result = with_state(runtime, |state| {
        state.advance_clock();
        state.sync(runtime);
        let entry = state.engines.entry(root).or_insert_with(|| RootEngine {
            engine: SmilEngine::new(),
            fingerprints: HashMap::new(),
        });
        f(&mut entry.engine)
    });
    runtime.request_realtime_rendering_opportunity();
    Some(result)
}

pub(super) fn begin_element(runtime: &PageScriptHost, animation: DomHandle, offset: f64) {
    let _ = with_animation_engine(runtime, animation, |engine| engine.begin_element(animation, offset));
}

pub(super) fn end_element(runtime: &PageScriptHost, animation: DomHandle, offset: f64) {
    let _ = with_animation_engine(runtime, animation, |engine| engine.end_element(animation, offset));
}

pub(super) fn start_time(runtime: &PageScriptHost, animation: DomHandle) -> Option<f64> {
    with_animation_engine(runtime, animation, |engine| engine.start_time(animation)).flatten()
}

pub(super) fn simple_duration(runtime: &PageScriptHost, animation: DomHandle) -> Option<f64> {
    with_animation_engine(runtime, animation, |engine| engine.simple_duration(animation)).flatten()
}

/// Document time of the animation's timeline; 0 for a detached element.
pub(super) fn current_time_of_animation(runtime: &PageScriptHost, animation: DomHandle) -> f64 {
    with_animation_engine(runtime, animation, |engine| engine.current_time()).unwrap_or(0.0)
}

pub(super) fn throw_no_current_interval(scope: &mut v8::PinScope<'_, '_>) {
    throw_dom_exception(
        scope,
        "InvalidStateError",
        11,
        "The animation has no current interval.",
    );
}

pub(super) fn throw_indefinite_duration(scope: &mut v8::PinScope<'_, '_>) {
    throw_dom_exception(
        scope,
        "NotSupportedError",
        9,
        "The simple duration is indefinite.",
    );
}

// ---- SVGSVGElement timing controls ---------------------------------------------------

#[derive(WebApiFunctionTemplate)]
#[webapi(interface = web_api_interfaces::SVGSVGElement, enumerable)]
struct SvgRootTimingDeclaration {
    #[webapi(method = "pauseAnimations", length = 0, callback = pause_animations)]
    pause_animations: (),
    #[webapi(method = "unpauseAnimations", length = 0, callback = unpause_animations)]
    unpause_animations: (),
    #[webapi(method = "animationsPaused", length = 0, callback = animations_paused)]
    animations_paused: (),
    #[webapi(method = "getCurrentTime", length = 0, callback = root_current_time)]
    get_current_time: (),
    #[webapi(method = "setCurrentTime", length = 1, callback = root_set_current_time)]
    set_current_time: (),
}

pub(super) fn install_svg_root_bindings<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    name: &str,
) {
    if name == "SVGSVGElement" {
        let prototype = template.prototype_template(scope);
        SvgRootTimingDeclaration::initialize_prototype_template(scope, prototype);
    }
}

#[derive(webidl::WebIdlArgs)]
#[webidl(prefix = "SVGSVGElement.setCurrentTime")]
struct SetCurrentTimeArgs {
    #[webidl(required, converter = "double")]
    seconds: f64,
}

fn root_receiver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<(*mut PageScriptHost, DomHandle)> {
    node_runtime_and_handle_from_object_or_detached(scope, args.this()).ok()
}

fn pause_animations<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some((runtime_ptr, handle)) = root_receiver(scope, &args) else {
        return;
    };
    let runtime = unsafe { &*runtime_ptr };
    let _ = with_root_engine(runtime, handle, |engine| engine.set_paused(true));
}

fn unpause_animations<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some((runtime_ptr, handle)) = root_receiver(scope, &args) else {
        return;
    };
    let runtime = unsafe { &*runtime_ptr };
    let _ = with_root_engine(runtime, handle, |engine| engine.set_paused(false));
}

fn animations_paused<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some((runtime_ptr, handle)) = root_receiver(scope, &args) else {
        return;
    };
    let runtime = unsafe { &*runtime_ptr };
    let paused = with_root_engine(runtime, handle, |engine| engine.paused()).unwrap_or(false);
    rv.set_bool(paused);
}

fn root_current_time<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some((runtime_ptr, handle)) = root_receiver(scope, &args) else {
        return;
    };
    let runtime = unsafe { &*runtime_ptr };
    let time = with_root_engine(runtime, handle, |engine| engine.current_time()).unwrap_or(0.0);
    rv.set_double(time);
}

fn root_set_current_time<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some((runtime_ptr, handle)) = root_receiver(scope, &args) else {
        return;
    };
    let Some(parsed) = webidl::parse_args::<SetCurrentTimeArgs>(scope, &args) else {
        return;
    };
    if !(parsed.seconds as f32).is_finite() {
        webidl::throw_type_error(
            scope,
            "SVGSVGElement.setCurrentTime: the time is outside the finite float range.",
        );
        return;
    }
    let runtime = unsafe { &*runtime_ptr };
    let _ = with_root_engine(runtime, handle, |engine| {
        engine.set_current_time(parsed.seconds)
    });
}
