//! Background compilation of classic scripts.
//!
//! When a script's text is known before it runs (async, defer and
//! parser-inserted external scripts wait for their turn after the fetch), the
//! page thread calls [`prepare_classic`]. That starts one of two V8 tasks on a
//! small worker pool:
//!
//! - the on-disk code cache has data for the script: deserialize it off the
//!   page thread (V8 `ConsumeCodeCacheTask`);
//! - otherwise, for scripts of at least 32 KiB: parse and compile off the page
//!   thread (V8 streaming task).
//!
//! When the script runs, [`crate::code_cache::compile_classic`] takes the
//! finished job for the same URL and text and only finalizes it. If the job
//! is still running the page thread waits for it, which is never slower than
//! compiling on the page thread from the start.
//!
//! Jobs live in an isolate slot, so they are destroyed with the isolate on its
//! own thread. Dropping a job waits for its worker to finish first.
//! Live streams ([`begin_live_stream`]) go further: V8 parses classic scripts
//! and modules while their bytes are still downloading, fed chunk by chunk
//! from the network. The finished job is used only when the streamed bytes
//! hash to exactly the text that runs (same URL, length and hash); otherwise
//! the script compiles normally. Modules whose text is known before they link
//! use [`prepare_module`].
//!
//! `ARIES_V8_BACKGROUND_COMPILE=0` turns this off.

use std::cell::RefCell;
use std::sync::mpsc::{Sender, channel};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use v8::script_streaming::{
    BytesSource, SourceChunks, ConsumeCodeCacheTask, ScriptStreamingTask, StreamedSource,
    StreamedSourceEncoding,
};

use crate::code_cache::{self, ScriptKind};

/// Scripts smaller than this compile fast enough on the page thread.
const STREAM_MIN_BYTES: usize = 32 * 1024;
/// Per isolate. Older jobs are finished and dropped first.
const MAX_JOBS: usize = 16;

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !matches!(
            std::env::var("ARIES_V8_BACKGROUND_COMPILE").as_deref(),
            Ok("0") | Ok("false") | Ok("off")
        )
    })
}

// ---------------------------------------------------------------------------
// Worker pool
// ---------------------------------------------------------------------------

type Work = Box<dyn FnOnce() + Send>;

fn pool() -> Option<&'static Mutex<Vec<Sender<Work>>>> {
    static POOL: OnceLock<Option<Mutex<Vec<Sender<Work>>>>> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism()
            .map(|count| count.get() / 2)
            .unwrap_or(1)
            .clamp(1, 4);
        let mut senders = Vec::with_capacity(threads);
        for index in 0..threads {
            let (tx, rx) = channel::<Work>();
            let spawned = std::thread::Builder::new()
                .name(format!("aries-v8-compile-{index}"))
                .spawn(move || {
                    while let Ok(work) = rx.recv() {
                        work();
                    }
                });
            if spawned.is_ok() {
                senders.push(tx);
            }
        }
        (!senders.is_empty()).then(|| Mutex::new(senders))
    })
    .as_ref()
}

fn submit(work: Work) -> Result<(), Work> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let Some(pool) = pool() else {
        return Err(work);
    };
    let senders = pool.lock();
    let index = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % senders.len();
    senders[index].send(work).map_err(|error| error.0)
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

enum Payload {
    Stream {
        source: StreamedSource,
        task: ScriptStreamingTask,
    },
    Consume {
        task: ConsumeCodeCacheTask,
    },
}

/// Hand-off slot between the page thread and the worker.
struct Slot {
    payload: Mutex<Option<Payload>>,
    done: Mutex<bool>,
    ready: Condvar,
}

impl Slot {
    fn wait(&self) {
        let mut done = self.done.lock();
        while !*done {
            self.ready.wait(&mut done);
        }
    }
}

/// How a job identifies the text it compiled.
enum JobDigest {
    /// Text known when the job started.
    Known { len: usize, hash: (u64, u64) },
    /// Text still downloading; filled in when the body ended completely.
    Live(Arc<Mutex<LiveDigest>>),
}

#[derive(Default)]
struct LiveDigest {
    /// `Some` once every byte arrived; `None` while streaming or after an abort.
    complete: Option<(usize, (u64, u64))>,
}

struct Job {
    url: String,
    module: bool,
    digest: JobDigest,
    /// Set on drop so a live source stops waiting for bytes.
    abort: Option<Arc<AtomicBool>>,
    /// Cached bytes the consume task was started with (the final compile
    /// needs the same bytes).
    cache_bytes: Option<Vec<u8>>,
    slot: Arc<Slot>,
}

impl Job {
    fn matches(&self, url: &str, source: &str, module: bool) -> bool {
        if self.url != url || self.module != module {
            return false;
        }
        match &self.digest {
            JobDigest::Known { len, hash } => {
                *len == source.len() && *hash == code_cache::source_hash(source)
            }
            JobDigest::Live(digest) => digest.lock().complete.is_some_and(|(len, hash)| {
                len == source.len() && hash == code_cache::source_hash(source)
            }),
        }
    }

    /// Wait for the worker and take the V8 objects back.
    fn finish(self) -> Option<(Payload, Option<Vec<u8>>)> {
        self.slot.wait();
        let payload = self.slot.payload.lock().take();
        let bytes = self.cache_bytes.clone();
        payload.map(|payload| (payload, bytes))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(abort) = &self.abort {
            abort.store(true, Ordering::SeqCst);
        }
        // The worker may still use the V8 objects: wait, then drop them here
        // on the isolate's thread.
        self.slot.wait();
        drop(self.slot.payload.lock().take());
    }
}

#[derive(Default)]
struct BackgroundCompiles {
    jobs: RefCell<Vec<Job>>,
}

fn start(payload: Payload) -> Option<Arc<Slot>> {
    let slot = Arc::new(Slot {
        payload: Mutex::new(Some(payload)),
        done: Mutex::new(false),
        ready: Condvar::new(),
    });
    let worker_slot = slot.clone();
    let work: Work = Box::new(move || {
        let taken = worker_slot.payload.lock().take();
        let finished = taken.map(|payload| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let mut payload = payload;
                match &mut payload {
                    Payload::Stream { task, .. } => task.run(),
                    Payload::Consume { task } => task.run(),
                }
                payload
            }))
        });
        if let Some(Ok(payload)) = finished {
            *worker_slot.payload.lock() = Some(payload);
        }
        *worker_slot.done.lock() = true;
        worker_slot.ready.notify_all();
    });
    match submit(work) {
        Ok(()) => Some(slot),
        Err(work) => {
            // No pool: run inline so the payload is still usable.
            work();
            Some(slot)
        }
    }
}

thread_local! {
    /// Classic scripts whose text arrived (fetch finished) on this thread but
    /// whose isolate was not at hand. Drained by [`prepare_queued`].
    static QUEUED: RefCell<std::collections::VecDeque<(String, Arc<str>)>> =
        const { RefCell::new(std::collections::VecDeque::new()) };
}

/// Note a classic script whose fetch just completed, so its code cache
/// deserialization or streaming parse can start on a background thread
/// before the script's turn (async and defer scripts can wait a long time).
/// The isolate picks the work up at the next [`prepare_queued`] call. Short
/// scripts are skipped unless a code cache exists for them; that check runs
/// in [`prepare_classic`].
pub fn queue_classic(url: &str, source: &str) {
    if !enabled() || url.is_empty() || source.is_empty() {
        return;
    }
    QUEUED.with(|queued| {
        let Ok(mut queued) = queued.try_borrow_mut() else {
            return;
        };
        if queued
            .iter()
            .any(|(queued_url, text)| queued_url == url && text.len() == source.len())
        {
            return;
        }
        while queued.len() >= MAX_JOBS {
            queued.pop_front();
        }
        queued.push_back((url.to_owned(), Arc::from(source)));
    });
}

thread_local! {
    static QUEUED_MODULES: RefCell<std::collections::VecDeque<(String, Arc<str>)>> =
        const { RefCell::new(std::collections::VecDeque::new()) };
}

/// Note a module script whose fetch completed; its background compile starts
/// at the next [`prepare_queued`].
pub fn queue_module(url: &str, source: &str) {
    if !enabled() || url.is_empty() || source.len() < STREAM_MIN_BYTES {
        return;
    }
    QUEUED_MODULES.with(|queued| {
        let Ok(mut queued) = queued.try_borrow_mut() else {
            return;
        };
        if queued
            .iter()
            .any(|(queued_url, text)| queued_url == url && text.len() == source.len())
        {
            return;
        }
        while queued.len() >= MAX_JOBS {
            queued.pop_front();
        }
        queued.push_back((url.to_owned(), Arc::from(source)));
    });
}

/// Start the work noted by [`queue_classic`] on this thread. Call on the
/// isolate's thread with the isolate entered.
pub fn prepare_queued(isolate: &mut v8::Isolate) {
    let pending: Vec<(String, Arc<str>)> = QUEUED.with(|queued| {
        queued
            .try_borrow_mut()
            .map(|mut queued| queued.drain(..).collect())
            .unwrap_or_default()
    });
    for (url, source) in pending {
        prepare_classic(isolate, &url, &source);
    }
    register_isolate_thread();
    let live: Vec<PendingLive> = LIVE_QUEUED.with(|queued| {
        queued
            .try_borrow_mut()
            .map(|mut queued| {
                prune_live_queue(&mut queued);
                std::mem::take(&mut *queued)
            })
            .unwrap_or_default()
    });
    for pending in live {
        start_live(isolate, pending);
    }
    let modules: Vec<(String, Arc<str>)> = QUEUED_MODULES.with(|queued| {
        queued
            .try_borrow_mut()
            .map(|mut queued| queued.drain(..).collect())
            .unwrap_or_default()
    });
    for (url, source) in modules {
        prepare_module(isolate, &url, &source);
    }
}

/// Start background work for a classic script whose text is known before it
/// runs. Call on the isolate's thread with the isolate entered. `url` must be
/// the script URL later used to run it.
pub fn prepare_classic(isolate: &mut v8::Isolate, url: &str, source: &str) {
    if !enabled() || url.is_empty() {
        return;
    }
    if let Some(compiles) = isolate.get_slot::<BackgroundCompiles>()
        && compiles.jobs.borrow().iter().any(|job| job.matches(url, source, false))
    {
        return;
    }
    let (payload, cache_bytes) =
        if let Some(bytes) = code_cache::peek_data(url, source, ScriptKind::Classic) {
            let Some(task) = ConsumeCodeCacheTask::start(isolate, &bytes) else {
                return;
            };
            (Payload::Consume { task }, Some(bytes))
        } else if source.len() >= STREAM_MIN_BYTES {
            let bytes: Arc<[u8]> = Arc::from(source.as_bytes());
            let mut streamed =
                StreamedSource::new(BytesSource::new(bytes), StreamedSourceEncoding::Utf8);
            let Some(task) = streamed.start(isolate, false) else {
                return;
            };
            (
                Payload::Stream {
                    source: streamed,
                    task,
                },
                None,
            )
        } else {
            return;
        };
    let Some(slot) = start(payload) else {
        return;
    };
    push_job(
        isolate,
        Job {
            url: url.to_owned(),
            module: false,
            digest: JobDigest::Known {
                len: source.len(),
                hash: code_cache::source_hash(source),
            },
            abort: None,
            cache_bytes,
            slot,
        },
    );
}

fn push_job(isolate: &mut v8::Isolate, job: Job) {
    if isolate.get_slot::<BackgroundCompiles>().is_none() {
        isolate.set_slot(BackgroundCompiles::default());
    }
    let Some(compiles) = isolate.get_slot::<BackgroundCompiles>() else {
        return;
    };
    let mut jobs = compiles.jobs.borrow_mut();
    while jobs.len() >= MAX_JOBS {
        drop(jobs.remove(0));
    }
    jobs.push(job);
}

/// Start a background parse and compile of a module script whose text is
/// known before it is instantiated (module graph fetches finish long before
/// the graph links). Modules of at least 32 KiB only.
pub fn prepare_module(isolate: &mut v8::Isolate, url: &str, source: &str) {
    if !enabled() || url.is_empty() || source.len() < STREAM_MIN_BYTES {
        return;
    }
    if let Some(compiles) = isolate.get_slot::<BackgroundCompiles>()
        && compiles.jobs.borrow().iter().any(|job| job.matches(url, source, true))
    {
        return;
    }
    // A cached module is consumed on the page thread (fast); skip streaming.
    if code_cache::peek_data(url, source, ScriptKind::Module).is_some() {
        return;
    }
    let bytes: Arc<[u8]> = Arc::from(source.as_bytes());
    let mut streamed = StreamedSource::new(BytesSource::new(bytes), StreamedSourceEncoding::Utf8);
    let Some(task) = streamed.start(isolate, true) else {
        return;
    };
    let Some(slot) = start(Payload::Stream {
        source: streamed,
        task,
    }) else {
        return;
    };
    push_job(
        isolate,
        Job {
            url: url.to_owned(),
            module: true,
            digest: JobDigest::Known {
                len: source.len(),
                hash: code_cache::source_hash(source),
            },
            abort: None,
            cache_bytes: None,
            slot,
        },
    );
}

/// Take a finished background module compile for this exact URL and text.
pub(crate) fn take_module(isolate: &v8::Isolate, url: &str, source: &str) -> Option<StreamedSource> {
    let compiles = isolate.get_slot::<BackgroundCompiles>()?;
    let job = {
        let mut jobs = compiles.jobs.borrow_mut();
        let index = jobs.iter().position(|job| job.matches(url, source, true))?;
        jobs.remove(index)
    };
    match job.finish()?.0 {
        Payload::Stream { source, task } => {
            drop(task);
            Some(source)
        }
        Payload::Consume { .. } => None,
    }
}

// ---------------------------------------------------------------------------
// Live streaming: compile while the script is still downloading
// ---------------------------------------------------------------------------

/// Live streams at once per process. Each holds one thread while it waits
/// for network bytes, so they do not use the shared compile pool.
const MAX_LIVE_STREAMS: usize = 6;
static LIVE_STREAMS: AtomicUsize = AtomicUsize::new(0);

/// Network side of a live stream. `push` each body chunk as it arrives and
/// `end` once; dropping without `end(true)` aborts the stream.
pub struct LiveStreamFeed {
    tx: Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
    state: Mutex<LiveFeedState>,
    digest: Arc<Mutex<LiveDigest>>,
    /// Shared with the queued start: bytes waiting in the channel before
    /// V8 began reading, and whether it began.
    unstarted: Arc<UnstartedBytes>,
}

/// Bytes a live stream holds before its V8 task starts. Capped per stream
/// and in total; past either cap the stream is aborted and its bytes freed.
#[derive(Default)]
struct UnstartedBytes {
    /// (bytes waiting, V8 started or stream gone)
    state: Mutex<(usize, bool)>,
}

/// Unstarted bytes one stream may hold.
const MAX_UNSTARTED_STREAM_BYTES: usize = 8 * 1024 * 1024;
/// Unstarted bytes all streams of the process may hold.
const MAX_UNSTARTED_TOTAL_BYTES: usize = 32 * 1024 * 1024;
static UNSTARTED_TOTAL: AtomicUsize = AtomicUsize::new(0);
/// A queued stream not started within this time is dropped (its thread runs
/// no isolate, or the isolate is idle); dropping frees its buffered bytes.
const MAX_UNSTARTED_AGE: Duration = Duration::from_secs(10);

impl UnstartedBytes {
    /// Account `len` more bytes; false when a cap is exceeded.
    fn add(&self, len: usize) -> bool {
        let mut state = self.state.lock();
        if state.1 {
            return true;
        }
        state.0 += len;
        let total = UNSTARTED_TOTAL.fetch_add(len, Ordering::SeqCst) + len;
        state.0 <= MAX_UNSTARTED_STREAM_BYTES && total <= MAX_UNSTARTED_TOTAL_BYTES
    }

    /// Stop counting (V8 is reading, or the stream is gone).
    fn release(&self) {
        let mut state = self.state.lock();
        if !state.1 {
            state.1 = true;
            UNSTARTED_TOTAL.fetch_sub(std::mem::take(&mut state.0), Ordering::SeqCst);
        }
    }
}

// The feed is handed to network tasks on other threads.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<LiveStreamFeed>();
};

struct LiveFeedState {
    hash: Option<code_cache::StreamingSourceHash>,
    len: usize,
    /// Trailing bytes of an unfinished UTF-8 sequence, sent with the next chunk.
    tail: Vec<u8>,
}

impl LiveStreamFeed {
    pub fn push(&self, bytes: &[u8]) {
        let mut state = self.state.lock();
        let Some(hash) = state.hash.as_mut() else {
            return;
        };
        hash.update(bytes);
        state.len += bytes.len();
        let mut chunk = std::mem::take(&mut state.tail);
        chunk.extend_from_slice(bytes);
        let keep = incomplete_utf8_suffix(&chunk);
        state.tail = chunk.split_off(chunk.len() - keep);
        drop(state);
        if chunk.is_empty() {
            return;
        }
        if !self.unstarted.add(chunk.len()) {
            // V8 has not started and the bytes would pile up: give up on
            // streaming this script; it compiles the normal way.
            self.abort();
            return;
        }
        let failed = self
            .tx
            .lock()
            .as_ref()
            .is_some_and(|tx| tx.send(chunk).is_err());
        if failed {
            self.abort();
        }
    }

    pub fn end(&self, complete: bool) {
        let mut state = self.state.lock();
        let Some(hash) = state.hash.take() else {
            return;
        };
        let tail = std::mem::take(&mut state.tail);
        if complete {
            if !tail.is_empty()
                && let Some(tx) = self.tx.lock().as_ref()
            {
                let _ = tx.send(tail);
            }
            self.digest.lock().complete = Some((state.len, hash.finish()));
        }
        drop(state);
        // Closing the channel ends the V8 source (read returns 0).
        self.tx.lock().take();
    }

    fn abort(&self) {
        self.state.lock().hash = None;
        self.tx.lock().take();
    }
}

impl Drop for LiveStreamFeed {
    fn drop(&mut self) {
        self.end(false);
    }
}

impl Drop for PendingLive {
    fn drop(&mut self) {
        // Never started: its channel (and bytes) go away with it.
        self.unstarted.release();
    }
}

/// Bytes at the end of `bytes` that start a UTF-8 sequence not yet complete.
fn incomplete_utf8_suffix(bytes: &[u8]) -> usize {
    let start = bytes.len().saturating_sub(3);
    for index in (start..bytes.len()).rev() {
        let byte = bytes[index];
        if byte & 0xC0 == 0x80 {
            continue;
        }
        let needed = match byte {
            0x00..=0x7F => 1,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        let have = bytes.len() - index;
        return if have < needed { have } else { 0 };
    }
    0
}

/// V8 side of a live stream: blocks for the next chunk, returns 0 at the end
/// or when the job was dropped.
struct ChannelSource {
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    position: usize,
    abort: Arc<AtomicBool>,
}

impl SourceChunks for ChannelSource {
    fn read(&mut self, buffer: &mut [u8]) -> usize {
        loop {
            if self.position < self.pending.len() {
                let count = (self.pending.len() - self.position).min(buffer.len());
                buffer[..count].copy_from_slice(&self.pending[self.position..self.position + count]);
                self.position += count;
                return count;
            }
            if self.abort.load(Ordering::SeqCst) {
                return 0;
            }
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(chunk) => {
                    self.pending = chunk;
                    self.position = 0;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return 0,
            }
        }
    }
}

struct PendingLive {
    url: String,
    module: bool,
    rx: Option<std::sync::mpsc::Receiver<Vec<u8>>>,
    digest: Arc<Mutex<LiveDigest>>,
    unstarted: Arc<UnstartedBytes>,
    queued_at: std::time::Instant,
}

thread_local! {
    static LIVE_QUEUED: RefCell<Vec<PendingLive>> = const { RefCell::new(Vec::new()) };
    /// Set once this thread drained work into an isolate.
    static ISOLATE_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark the calling thread as one that runs an isolate and calls
/// [`prepare_queued`]. Live streams begun on other threads could never start
/// (V8 streaming must start on the isolate's own thread), so they are
/// refused there unless the thread is marked. Isolate owners call this when
/// they create their isolate; [`prepare_queued`] also marks the thread.
pub fn register_isolate_thread() {
    ISOLATE_THREAD.with(|flag| flag.set(true));
}

/// Drop queued live streams that waited too long; frees their bytes.
fn prune_live_queue(queued: &mut Vec<PendingLive>) {
    let now = std::time::Instant::now();
    queued.retain(|pending| now.duration_since(pending.queued_at) < MAX_UNSTARTED_AGE);
}

/// Begin compiling a classic script or module while it downloads. Call on
/// the thread of the isolate that will run it, when the fetch is issued. The
/// V8 task starts at the next [`prepare_queued`]; bytes pushed before that
/// wait in the channel. `None` when off or too many streams run.
pub fn begin_live_stream(url: &str, module: bool) -> Option<Arc<LiveStreamFeed>> {
    if !enabled() || url.is_empty() {
        return None;
    }
    // Route: V8 streaming starts only on the isolate's own thread. A call
    // from a thread that runs no isolate is refused instead of queueing work
    // that could never start.
    if !ISOLATE_THREAD.with(std::cell::Cell::get) {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let digest = Arc::new(Mutex::new(LiveDigest::default()));
    let unstarted = Arc::new(UnstartedBytes::default());
    let queued = LIVE_QUEUED.with(|queued| {
        let Ok(mut queued) = queued.try_borrow_mut() else {
            return false;
        };
        prune_live_queue(&mut queued);
        if queued.len() >= MAX_JOBS {
            return false;
        }
        queued.push(PendingLive {
            url: url.to_owned(),
            module,
            rx: Some(rx),
            digest: digest.clone(),
            unstarted: unstarted.clone(),
            queued_at: std::time::Instant::now(),
        });
        true
    });
    queued.then(|| {
        Arc::new(LiveStreamFeed {
            tx: Mutex::new(Some(tx)),
            state: Mutex::new(LiveFeedState {
                hash: Some(code_cache::StreamingSourceHash::new()),
                len: 0,
                tail: Vec::new(),
            }),
            digest,
            unstarted,
        })
    })
}

fn start_live(isolate: &mut v8::Isolate, mut pending: PendingLive) {
    let Some(rx) = pending.rx.take() else {
        return;
    };
    if LIVE_STREAMS.fetch_add(1, Ordering::SeqCst) >= MAX_LIVE_STREAMS {
        LIVE_STREAMS.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    // V8 reads from here on: these bytes no longer count as waiting.
    pending.unstarted.release();
    let abort = Arc::new(AtomicBool::new(false));
    let source = ChannelSource {
        rx,
        pending: Vec::new(),
        position: 0,
        abort: abort.clone(),
    };
    let mut streamed = StreamedSource::new(source, StreamedSourceEncoding::Utf8);
    let Some(task) = streamed.start(isolate, pending.module) else {
        LIVE_STREAMS.fetch_sub(1, Ordering::SeqCst);
        return;
    };
    let slot = Arc::new(Slot {
        payload: Mutex::new(Some(Payload::Stream {
            source: streamed,
            task,
        })),
        done: Mutex::new(false),
        ready: Condvar::new(),
    });
    let worker_slot = slot.clone();
    let run = move || {
        let taken = worker_slot.payload.lock().take();
        if let Some(mut payload) = taken {
            let finished = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Payload::Stream { task, .. } = &mut payload {
                    task.run();
                }
            }));
            if finished.is_ok() {
                *worker_slot.payload.lock() = Some(payload);
            }
        }
        LIVE_STREAMS.fetch_sub(1, Ordering::SeqCst);
        *worker_slot.done.lock() = true;
        worker_slot.ready.notify_all();
    };
    let spawned = std::thread::Builder::new()
        .name("aries-v8-live-stream".to_owned())
        .spawn(run);
    if spawned.is_err() {
        // No thread: the task never ran, so its payload cannot be finished.
        // Drop it here on the isolate's thread and keep no job.
        LIVE_STREAMS.fetch_sub(1, Ordering::SeqCst);
        drop(slot.payload.lock().take());
        *slot.done.lock() = true;
        return;
    }
    push_job(
        isolate,
        Job {
            url: std::mem::take(&mut pending.url),
            module: pending.module,
            digest: JobDigest::Live(pending.digest.clone()),
            abort: Some(abort),
            cache_bytes: None,
            slot,
        },
    );
}

/// What [`take_classic`] hands back to the compiler.
pub(crate) enum Prepared {
    Streamed(StreamedSource),
    Consume {
        task: ConsumeCodeCacheTask,
        bytes: Vec<u8>,
    },
}

/// Take a finished (or nearly finished) job for this exact URL and text.
pub(crate) fn take_classic(isolate: &v8::Isolate, url: &str, source: &str) -> Option<Prepared> {
    let compiles = isolate.get_slot::<BackgroundCompiles>()?;
    let job = {
        let mut jobs = compiles.jobs.borrow_mut();
        let index = jobs.iter().position(|job| job.matches(url, source, false))?;
        jobs.remove(index)
    };
    let (payload, bytes) = job.finish()?;
    match payload {
        Payload::Stream { source, task } => {
            drop(task);
            Some(Prepared::Streamed(source))
        }
        Payload::Consume { task } => Some(Prepared::Consume {
            task,
            bytes: bytes?,
        }),
    }
}
