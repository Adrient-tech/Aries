//! Process-wide state of the CSS Paint API and CSS Layout API worklets.
//!
//! Everything here is plain Rust: the page thread (layout, paint capture,
//! `Worklet.addModule`) and the worklet threads (`registerPaint`,
//! `registerLayout`, rendering) meet in this store. It implements
//! [`aries_layout::CssWorkletHost`], so the layout crate reaches worklets
//! without knowing about V8.
//!
//! One *document* is one window realm that opened a worklet. Layout and paint
//! capture do not carry a document identity, so the renderer marks the document
//! being laid out or painted with [`ActiveDocumentGuard`].

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

use aries_layout::{
    CssWorkletHost, LayoutWorkletChildConstraints, LayoutWorkletChildren, LayoutWorkletDefinition,
    LayoutWorkletIntrinsicSizes, LayoutWorkletPlacement, LayoutWorkletRequest, LayoutWorkletResult,
    PaintWorkletDefinition, PaintWorkletImage, PaintWorkletRequest,
};
use serde_json::{Value, json};

/// Rendered paint images kept per document.
const MAX_CACHED_IMAGES: usize = 96;
/// Bytes of rendered paint images kept per document.
const MAX_CACHED_BYTES: usize = 192 * 1024 * 1024;
/// Longest edge of a paint worklet image in device pixels.
const MAX_IMAGE_EDGE: f32 = 16384.0;
/// A layout worklet that stays silent this long is treated as failed.
const LAYOUT_EVENT_TIMEOUT: Duration = Duration::from_secs(3);
/// After a layout timeout the document's layout worklets are skipped this long.
const LAYOUT_BACKOFF: Duration = Duration::from_secs(5);
/// How long a worklet thread waits for the layout engine to answer a child call.
const CHILD_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Which worklet a task is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum WorkletKind {
    Paint,
    Layout,
}

impl WorkletKind {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "paint" => Some(Self::Paint),
            "layout" => Some(Self::Layout),
            _ => None,
        }
    }
}

/// What a page-side change did, for the invalidation hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Invalidation {
    /// A paint image became ready or a paint class was registered.
    Paint,
    /// A layout class was registered.
    Layout,
}

/// The renderer's reaction to [`Invalidation`]: request a rendering update
/// (with a full layout for [`Invalidation::Layout`]) for the document.
pub(crate) type InvalidationHook = Arc<dyn Fn(u64, Invalidation) + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PaintKey(String);

impl PaintKey {
    fn new(request: &PaintWorkletRequest) -> Self {
        let mut key = String::new();
        key.push_str(&request.name);
        key.push('\u{1}');
        key.push_str(&format!(
            "{:.3}x{:.3}@{:.3}",
            request.width, request.height, request.device_scale_factor
        ));
        for (name, value) in &request.properties {
            key.push('\u{2}');
            key.push_str(name);
            key.push('\u{3}');
            key.push_str(value);
        }
        for argument in &request.arguments {
            key.push('\u{4}');
            key.push_str(argument);
        }
        Self(key)
    }
}

/// The image slot of one key.
enum ImageSlot {
    Pending,
    Failed,
    Ready(Arc<aries_image::RgbaImage>),
}

/// The newest ready image of a (name, size) pair, shown while a newer one for
/// changed inputs renders, so an animated property never flashes blank.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SizeKey {
    name: String,
    width_milli: i64,
    height_milli: i64,
    scale_milli: i64,
}

fn milli(value: f64) -> i64 {
    (value * 1000.0).round() as i64
}

impl SizeKey {
    fn new(request: &PaintWorkletRequest) -> Self {
        Self {
            name: request.name.clone(),
            width_milli: milli(f64::from(request.width)),
            height_milli: milli(f64::from(request.height)),
            scale_milli: milli(f64::from(request.device_scale_factor)),
        }
    }
}

/// A unit of work for a worklet thread.
pub(crate) enum Task {
    Module { request: u64, url: String },
    Paint { id: u64, key: PaintKey, request: PaintWorkletRequest },
    Layout { session: u64, request: LayoutWorkletRequest, intrinsic: bool },
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ChildCall {
    LayoutNextFragment(LayoutWorkletChildConstraints),
    IntrinsicSizes,
}

/// What the worklet thread tells the waiting layout pass.
enum SessionEvent {
    ChildCall { call: u64, child: usize, what: ChildCall },
    Done(Value),
    Failed,
}

#[derive(Default)]
struct Session {
    events: VecDeque<SessionEvent>,
    replies: HashMap<u64, String>,
    /// Set when the layout pass gave up; child calls then fail at once.
    cancelled: bool,
}

#[derive(Default)]
struct ModuleResult {
    ok: bool,
    error: String,
}

#[derive(Default)]
struct State {
    paint_classes: HashMap<String, PaintWorkletDefinition>,
    layout_classes: HashMap<String, LayoutWorkletDefinition>,
    paint_tasks: VecDeque<Task>,
    layout_tasks: VecDeque<Task>,
    images: HashMap<PaintKey, ImageSlot>,
    image_order: VecDeque<PaintKey>,
    image_bytes: usize,
    last_ready: HashMap<SizeKey, Arc<aries_image::RgbaImage>>,
    sessions: HashMap<u64, Session>,
    module_results: HashMap<u64, ModuleResult>,
    next_task: u64,
    layout_backoff_until: Option<Instant>,
    closed: bool,
}

pub(crate) struct Document {
    id: u64,
    state: Mutex<State>,
    wake: Condvar,
}

impl Document {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

static ACTIVE_DOCUMENT: AtomicU64 = AtomicU64::new(0);

/// Marks a document as the one being laid out or painted until dropped.
pub(crate) struct ActiveDocumentGuard {
    previous: u64,
}

impl ActiveDocumentGuard {
    pub(crate) fn new(document: u64) -> Self {
        Self { previous: ACTIVE_DOCUMENT.swap(document, Ordering::SeqCst) }
    }
}

impl Drop for ActiveDocumentGuard {
    fn drop(&mut self) {
        ACTIVE_DOCUMENT.store(self.previous, Ordering::SeqCst);
    }
}

pub(crate) struct CssWorkletStore {
    documents: Mutex<HashMap<u64, Arc<Document>>>,
    next_document: AtomicU64,
    hook: RwLock<Option<InvalidationHook>>,
}

static STORE: OnceLock<Arc<CssWorkletStore>> = OnceLock::new();

impl CssWorkletStore {
    /// The process-wide store.
    pub(crate) fn global() -> &'static Arc<CssWorkletStore> {
        STORE.get_or_init(|| {
            Arc::new(CssWorkletStore {
                documents: Mutex::new(HashMap::new()),
                next_document: AtomicU64::new(1),
                hook: RwLock::new(None),
            })
        })
    }

    /// Registers this store as the layout crate's worklet host.
    pub(crate) fn install_as_layout_host() {
        let host: Arc<dyn CssWorkletHost> = Self::global().clone();
        aries_layout::set_css_worklet_host(Some(host));
    }

    pub(crate) fn set_invalidation_hook(&self, hook: Option<InvalidationHook>) {
        if let Ok(mut slot) = self.hook.write() {
            *slot = hook;
        }
    }

    fn notify(&self, document: u64, what: Invalidation) {
        let hook = self.hook.read().ok().and_then(|slot| slot.clone());
        if let Some(hook) = hook {
            hook(document, what);
        }
    }

    pub(crate) fn open_document(&self) -> u64 {
        let id = self.next_document.fetch_add(1, Ordering::SeqCst);
        let document = Arc::new(Document { id, state: Mutex::new(State::default()), wake: Condvar::new() });
        self.documents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, document);
        id
    }

    pub(crate) fn document_exists(&self, id: u64) -> bool {
        self.document(id).is_some()
    }

    fn document(&self, id: u64) -> Option<Arc<Document>> {
        self.documents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .cloned()
    }

    /// Ends a document: worklet threads receive `Shutdown`, layout passes in
    /// flight fail, and its cached images are dropped.
    pub(crate) fn close_document(&self, id: u64) {
        let removed = self
            .documents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
        if let Some(document) = removed {
            let mut state = document.lock();
            state.closed = true;
            state.paint_tasks.push_back(Task::Shutdown);
            state.layout_tasks.push_back(Task::Shutdown);
            for session in state.sessions.values_mut() {
                session.cancelled = true;
                session.events.push_back(SessionEvent::Failed);
            }
            state.images.clear();
            state.image_order.clear();
            state.image_bytes = 0;
            state.last_ready.clear();
            drop(state);
            document.wake.notify_all();
        }
    }

    /// Queues `addModule(url)` for a worklet thread.
    pub(crate) fn queue_module(&self, document: u64, kind: WorkletKind, request: u64, url: String) -> bool {
        let Some(document) = self.document(document) else { return false };
        let mut state = document.lock();
        let task = Task::Module { request, url };
        match kind {
            WorkletKind::Paint => state.paint_tasks.push_back(task),
            WorkletKind::Layout => state.layout_tasks.push_back(task),
        }
        drop(state);
        document.wake.notify_all();
        true
    }

    /// Module results the page has not collected yet, as `(request, ok, error)`.
    pub(crate) fn take_module_results(&self, document: u64) -> Vec<(u64, bool, String)> {
        let Some(document) = self.document(document) else { return Vec::new() };
        let mut state = document.lock();
        let mut results: Vec<(u64, bool, String)> = state
            .module_results
            .drain()
            .map(|(request, result)| (request, result.ok, result.error))
            .collect();
        results.sort_by_key(|(request, _, _)| *request);
        results
    }

    /// Worklet thread: reports a finished `addModule`.
    pub(crate) fn module_loaded(&self, document: u64, request: u64, ok: bool, error: String) {
        if let Some(document) = self.document(document) {
            document.lock().module_results.insert(request, ModuleResult { ok, error });
        }
    }

    /// Worklet thread: waits for its next task. `None` means nothing arrived
    /// within `timeout` (the thread should yield to its event loop and ask
    /// again) or the document is gone.
    pub(crate) fn next_task(&self, document: u64, kind: WorkletKind, timeout: Duration) -> Option<Task> {
        let document = self.document(document)?;
        let mut state = document.lock();
        let deadline = Instant::now() + timeout;
        loop {
            let queue = match kind {
                WorkletKind::Paint => &mut state.paint_tasks,
                WorkletKind::Layout => &mut state.layout_tasks,
            };
            if let Some(task) = queue.pop_front() {
                return Some(task);
            }
            let now = Instant::now();
            if now >= deadline || state.closed {
                return None;
            }
            let (next, _) = document
                .wake
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }

    /// Worklet thread: `registerPaint()`. Returns `false` for a duplicate name.
    pub(crate) fn register_paint(&self, document: u64, name: String, definition: PaintWorkletDefinition) -> bool {
        let Some(doc) = self.document(document) else { return false };
        {
            let mut state = doc.lock();
            if state.paint_classes.contains_key(&name) {
                return false;
            }
            state.paint_classes.insert(name, definition);
        }
        self.notify(document, Invalidation::Paint);
        true
    }

    /// Worklet thread: `registerLayout()`. Returns `false` for a duplicate name.
    pub(crate) fn register_layout(&self, document: u64, name: String, definition: LayoutWorkletDefinition) -> bool {
        let Some(doc) = self.document(document) else { return false };
        {
            let mut state = doc.lock();
            if state.layout_classes.contains_key(&name) {
                return false;
            }
            state.layout_classes.insert(name, definition);
        }
        self.notify(document, Invalidation::Layout);
        true
    }

    /// Worklet thread: a rendered paint image (`rgba` is straight alpha) or a
    /// failure (`rgba` is `None`).
    pub(crate) fn paint_done(&self, document: u64, id: u64, key: &str, size: (u32, u32), rgba: Option<Vec<u8>>) {
        let Some(doc) = self.document(document) else { return };
        let _ = id;
        {
            let mut state = doc.lock();
            let key = PaintKey(key.to_owned());
            let image = rgba
                .filter(|bytes| Some(bytes.len()) == (size.0 as usize).checked_mul(size.1 as usize).and_then(|n| n.checked_mul(4)))
                .map(|rgba| Arc::new(aries_image::RgbaImage { width: size.0, height: size.1, rgba }));
            match image {
                Some(image) => {
                    state.image_bytes += image.rgba.len();
                    if let Some(size_key) = parse_size_key(&key.0) {
                        if state.last_ready.len() >= 64 {
                            state.last_ready.clear();
                        }
                        state.last_ready.insert(size_key, image.clone());
                    }
                    state.images.insert(key.clone(), ImageSlot::Ready(image));
                }
                None => {
                    state.images.insert(key.clone(), ImageSlot::Failed);
                }
            }
            state.image_order.retain(|queued| queued != &key);
            state.image_order.push_back(key);
            evict_images(&mut state);
        }
        self.notify(document, Invalidation::Paint);
    }

    /// Worklet thread: `layout()` or `intrinsicSizes()` finished.
    pub(crate) fn layout_done(&self, document: u64, session: u64, result: Option<Value>) {
        let Some(doc) = self.document(document) else { return };
        let mut state = doc.lock();
        if let Some(session) = state.sessions.get_mut(&session) {
            session
                .events
                .push_back(result.map_or(SessionEvent::Failed, SessionEvent::Done));
        }
        drop(state);
        doc.wake.notify_all();
    }

    /// Worklet thread: `child.layoutNextFragment()` or `child.intrinsicSizes()`.
    /// Blocks until the layout pass answers; the reply is a JSON string.
    pub(crate) fn child_call(&self, document: u64, session: u64, child: usize, what: &Value) -> String {
        const FAILED: &str = "null";
        let Some(doc) = self.document(document) else { return FAILED.to_owned() };
        let call_kind = match what.get("call").and_then(Value::as_str) {
            Some("intrinsicSizes") => ChildCall::IntrinsicSizes,
            Some("layoutNextFragment") => {
                let read = |key: &str| what.get(key).and_then(Value::as_f64).map(|v| v as f32);
                ChildCall::LayoutNextFragment(LayoutWorkletChildConstraints {
                    available_inline_size: read("availableInlineSize"),
                    available_block_size: read("availableBlockSize"),
                    fixed_inline_size: read("fixedInlineSize"),
                    fixed_block_size: read("fixedBlockSize"),
                    percentage_inline_size: read("percentageInlineSize"),
                    percentage_block_size: read("percentageBlockSize"),
                })
            }
            _ => return FAILED.to_owned(),
        };
        let mut state = doc.lock();
        let call = {
            state.next_task += 1;
            state.next_task
        };
        let Some(entry) = state.sessions.get_mut(&session) else { return FAILED.to_owned() };
        if entry.cancelled {
            return FAILED.to_owned();
        }
        entry.events.push_back(SessionEvent::ChildCall { call, child, what: call_kind });
        doc.wake.notify_all();
        let deadline = Instant::now() + CHILD_REPLY_TIMEOUT;
        loop {
            let Some(entry) = state.sessions.get_mut(&session) else { return FAILED.to_owned() };
            if let Some(reply) = entry.replies.remove(&call) {
                return reply;
            }
            let now = Instant::now();
            if entry.cancelled || now >= deadline {
                return FAILED.to_owned();
            }
            let (next, _) = doc
                .wake
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }

    fn active_document(&self) -> Option<Arc<Document>> {
        self.document(ACTIVE_DOCUMENT.load(Ordering::SeqCst))
    }

    /// Runs one `layout()` / `intrinsicSizes()` round trip.
    fn run_session(
        &self,
        request: &LayoutWorkletRequest,
        children: &mut dyn LayoutWorkletChildren,
        intrinsic: bool,
    ) -> Option<Value> {
        let doc = self.active_document()?;
        let session_id = {
            let mut state = doc.lock();
            if state.closed {
                return None;
            }
            if state.layout_backoff_until.is_some_and(|until| Instant::now() < until) {
                return None;
            }
            state.next_task += 1;
            let id = state.next_task;
            state.sessions.insert(id, Session::default());
            state.layout_tasks.push_back(Task::Layout { session: id, request: request.clone(), intrinsic });
            id
        };
        doc.wake.notify_all();

        let mut outcome = None;
        loop {
            // Wait for the next event of this session.
            let event = {
                let mut state = doc.lock();
                let deadline = Instant::now() + LAYOUT_EVENT_TIMEOUT;
                loop {
                    let Some(session) = state.sessions.get_mut(&session_id) else { break None };
                    if let Some(event) = session.events.pop_front() {
                        break Some(event);
                    }
                    let now = Instant::now();
                    if now >= deadline || state.closed {
                        state.layout_backoff_until = Some(Instant::now() + LAYOUT_BACKOFF);
                        break None;
                    }
                    let (next, _) = doc
                        .wake
                        .wait_timeout(state, deadline - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state = next;
                }
            };
            match event {
                None | Some(SessionEvent::Failed) => break,
                Some(SessionEvent::Done(value)) => {
                    outcome = Some(value);
                    break;
                }
                Some(SessionEvent::ChildCall { call, child, what }) => {
                    // The lock is not held: answering measures a box, which may
                    // itself reach another layout worklet.
                    let reply = match what {
                        ChildCall::LayoutNextFragment(constraints) => {
                            let fragment = children.layout_child(child, &constraints);
                            json!({
                                "inlineSize": fragment.inline_size,
                                "blockSize": fragment.block_size,
                                "baseline": fragment.baseline,
                            })
                        }
                        ChildCall::IntrinsicSizes => {
                            let sizes = children.child_intrinsic_sizes(child);
                            json!({
                                "minContentSize": sizes.min_content_size,
                                "maxContentSize": sizes.max_content_size,
                            })
                        }
                    }
                    .to_string();
                    let mut state = doc.lock();
                    if let Some(session) = state.sessions.get_mut(&session_id) {
                        session.replies.insert(call, reply);
                    }
                    drop(state);
                    doc.wake.notify_all();
                }
            }
        }
        let mut state = doc.lock();
        if let Some(session) = state.sessions.get_mut(&session_id) {
            session.cancelled = true;
        }
        state.sessions.remove(&session_id);
        drop(state);
        doc.wake.notify_all();
        outcome
    }
}

/// `"name\u{1}WxH@S..."` -> the size key of a paint key.
fn parse_size_key(key: &str) -> Option<SizeKey> {
    let (name, rest) = key.split_once('\u{1}')?;
    let size = rest.split(['\u{2}', '\u{4}']).next()?;
    let (dimensions, scale) = size.split_once('@')?;
    let (width, height) = dimensions.split_once('x')?;
    Some(SizeKey {
        name: name.to_owned(),
        width_milli: milli(width.parse::<f64>().ok()?),
        height_milli: milli(height.parse::<f64>().ok()?),
        scale_milli: milli(scale.parse::<f64>().ok()?),
    })
}

fn evict_images(state: &mut State) {
    while (state.images.len() > MAX_CACHED_IMAGES || state.image_bytes > MAX_CACHED_BYTES)
        && let Some(oldest) = state.image_order.pop_front()
    {
        if let Some(ImageSlot::Ready(image)) = state.images.remove(&oldest) {
            state.image_bytes = state.image_bytes.saturating_sub(image.rgba.len());
        }
    }
}

fn number(value: &Value, key: &str) -> f32 {
    value.get(key).and_then(Value::as_f64).map_or(0.0, |v| v as f32)
}

impl CssWorkletHost for CssWorkletStore {
    fn paint_definition(&self, name: &str) -> Option<PaintWorkletDefinition> {
        self.active_document()?.lock().paint_classes.get(name).cloned()
    }

    fn paint_image(&self, request: &PaintWorkletRequest) -> PaintWorkletImage {
        let Some(doc) = self.active_document() else { return PaintWorkletImage::Failed };
        let max_edge = MAX_IMAGE_EDGE;
        if request.width * request.device_scale_factor > max_edge
            || request.height * request.device_scale_factor > max_edge
        {
            return PaintWorkletImage::Failed;
        }
        let key = PaintKey::new(request);
        let mut state = doc.lock();
        match state.images.get(&key) {
            Some(ImageSlot::Ready(image)) => return PaintWorkletImage::Ready(image.clone()),
            Some(ImageSlot::Failed) => return PaintWorkletImage::Failed,
            Some(ImageSlot::Pending) => {}
            None => {
                state.images.insert(key.clone(), ImageSlot::Pending);
                state.next_task += 1;
                let id = state.next_task;
                state.paint_tasks.push_back(Task::Paint { id, key: key.clone(), request: request.clone() });
                doc.wake.notify_all();
            }
        }
        match state.last_ready.get(&SizeKey::new(request)) {
            Some(previous) => PaintWorkletImage::Ready(previous.clone()),
            None => PaintWorkletImage::Pending,
        }
    }

    fn layout_definition(&self, name: &str) -> Option<LayoutWorkletDefinition> {
        self.active_document()?.lock().layout_classes.get(name).cloned()
    }

    fn layout_child_input_properties(&self) -> Vec<String> {
        let Some(doc) = self.active_document() else { return Vec::new() };
        let state = doc.lock();
        let mut names: Vec<String> = state
            .layout_classes
            .values()
            .flat_map(|class| class.child_input_properties.iter().cloned())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    fn run_layout(
        &self,
        request: &LayoutWorkletRequest,
        children: &mut dyn LayoutWorkletChildren,
    ) -> Option<LayoutWorkletResult> {
        let value = self.run_session(request, children, false)?;
        let placements = value
            .get("children")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|entry| {
                        Some(LayoutWorkletPlacement {
                            child_index: entry.get("child")?.as_u64()? as usize,
                            inline_offset: number(entry, "inlineOffset"),
                            block_offset: number(entry, "blockOffset"),
                            inline_size: number(entry, "inlineSize"),
                            block_size: number(entry, "blockSize"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(LayoutWorkletResult {
            inline_size: number(&value, "inlineSize"),
            block_size: number(&value, "blockSize"),
            placements,
            baseline: value.get("baseline").and_then(Value::as_f64).map(|v| v as f32),
        })
    }

    fn run_intrinsic_sizes(
        &self,
        request: &LayoutWorkletRequest,
        children: &mut dyn LayoutWorkletChildren,
    ) -> Option<LayoutWorkletIntrinsicSizes> {
        let value = self.run_session(request, children, true)?;
        Some(LayoutWorkletIntrinsicSizes {
            min_content_size: number(&value, "minContentSize"),
            max_content_size: number(&value, "maxContentSize"),
        })
    }
}

impl Task {
    /// The JSON the worklet script receives for this task.
    pub(crate) fn to_json(&self) -> String {
        match self {
            Task::Module { request, url } => json!({ "t": "module", "req": request, "url": url }),
            Task::Paint { id, key, request } => json!({
                "t": "paint",
                "id": id,
                "key": key.0,
                "name": request.name,
                "width": request.width,
                "height": request.height,
                "scale": request.device_scale_factor,
                "properties": request.properties,
                "arguments": request.arguments,
            }),
            Task::Layout { session, request, intrinsic } => json!({
                "t": if *intrinsic { "intrinsic" } else { "layout" },
                "session": session,
                "name": request.name,
                "constraints": {
                    "availableInlineSize": request.constraints.available_inline_size,
                    "availableBlockSize": request.constraints.available_block_size,
                    "fixedInlineSize": request.constraints.fixed_inline_size,
                    "fixedBlockSize": request.constraints.fixed_block_size,
                    "percentageInlineSize": request.constraints.percentage_inline_size,
                    "percentageBlockSize": request.constraints.percentage_block_size,
                },
                "border": request.border,
                "padding": request.padding,
                "scrollbar": request.scrollbar,
                "properties": request.properties,
                "childProperties": request.child_properties,
            }),
            Task::Shutdown => json!({ "t": "shutdown" }),
        }
        .to_string()
    }
}

impl Document {
    #[allow(dead_code)]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
}
