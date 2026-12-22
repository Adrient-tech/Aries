//! The network helper: a sandboxed process that owns libcurl and fetches URLs
//! for the browser, like a request server. The browser sends `ToHelper`
//! messages over the socket and gets `FromHelper` messages back (status and
//! headers, body chunks, done or failed).
//!
//! What it does not do (yet): cookies, the HTTP cache and `aries-fetch`'s
//! policy checks. Those still live in the engine; this helper is for fetches
//! made by the browser shell (wallpapers, update checks, sync) and the first
//! step toward moving the engine's transport out of process.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use aries_ipc::{Bytes, Channel, DecodeError, Decoder, Encoder, IpcError, Wire};
use url::Url;

use crate::spawn::{HELPER_FD, HelperProcess, spawn_helper};

/// Most fetches the helper runs at the same time.
const HELPER_MAX_ACTIVE: usize = 16;
/// Most fetches the browser keeps in flight; more are refused so the caller
/// falls back to in-process networking.
const CLIENT_MAX_INFLIGHT: usize = 12;
/// Failures in a row before the browser stops using the helper.
const MAX_FAILURES: u32 = 3;
const MAX_HEADERS: usize = 256;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_REDIRECTS: u32 = 10;
/// Largest message the browser accepts from the helper.
const MAX_REPLY_FRAME: usize = 1024 * 1024;
const MAX_TIMEOUT_MS: u32 = 10 * 60 * 1000;

/// One fetch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub follow_redirects: bool,
    pub timeout_ms: u32,
    /// The body is cut off with an error when it grows past this.
    pub max_body: u64,
}

impl Wire for NetRequest {
    fn encode(&self, out: &mut Encoder) {
        out.str(&self.method).str(&self.url);
        self.headers.encode(out);
        out.bytes(&self.body)
            .bool(self.follow_redirects)
            .u32(self.timeout_ms)
            .u64(self.max_body);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            method: input.string()?,
            url: input.string()?,
            headers: input.get()?,
            body: input.bytes()?.to_vec(),
            follow_redirects: input.bool()?,
            timeout_ms: input.u32()?,
            max_body: input.u64()?,
        })
    }
}

/// Browser to helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToHelper {
    Fetch { id: u64, request: NetRequest },
    Cancel { id: u64 },
    /// The listening socket for the network broker travels with this message
    /// (see `broker.rs`).
    ServeBroker,
}

impl Wire for ToHelper {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Fetch { id, request } => {
                out.u8(0).u64(*id);
                request.encode(out);
            }
            Self::Cancel { id } => {
                out.u8(1).u64(*id);
            }
            Self::ServeBroker => {
                out.u8(2);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        match input.u8()? {
            0 => Ok(Self::Fetch {
                id: input.u64()?,
                request: input.get()?,
            }),
            1 => Ok(Self::Cancel { id: input.u64()? }),
            2 => Ok(Self::ServeBroker),
            other => Err(DecodeError::BadTag(other)),
        }
    }
}

/// Helper to browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromHelper {
    Head { id: u64, status: u32, headers: Vec<(String, String)> },
    Chunk { id: u64, data: Bytes },
    Done { id: u64, final_url: String },
    Failed { id: u64, message: String },
}

impl FromHelper {
    fn id(&self) -> u64 {
        match self {
            Self::Head { id, .. } | Self::Chunk { id, .. } | Self::Done { id, .. } | Self::Failed { id, .. } => *id,
        }
    }
}

impl Wire for FromHelper {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Head { id, status, headers } => {
                out.u8(0).u64(*id).u32(*status);
                headers.encode(out);
            }
            Self::Chunk { id, data } => {
                out.u8(1).u64(*id);
                data.encode(out);
            }
            Self::Done { id, final_url } => {
                out.u8(2).u64(*id).str(final_url);
            }
            Self::Failed { id, message } => {
                out.u8(3).u64(*id).str(message);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        match input.u8()? {
            0 => Ok(Self::Head {
                id: input.u64()?,
                status: input.u32()?,
                headers: input.get()?,
            }),
            1 => Ok(Self::Chunk {
                id: input.u64()?,
                data: input.get()?,
            }),
            2 => Ok(Self::Done {
                id: input.u64()?,
                final_url: input.string()?,
            }),
            3 => Ok(Self::Failed {
                id: input.u64()?,
                message: input.string()?,
            }),
            other => Err(DecodeError::BadTag(other)),
        }
    }
}

fn is_http(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

fn header_is_safe(name: &str, value: &str) -> bool {
    !name.is_empty()
        && !name.bytes().any(|b| b <= b' ' || b == b':' || b == 0x7f)
        && !value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

// ---- Helper side -------------------------------------------------------------

/// Entry point of `aries --aries-helper=network`. Takes the socket at
/// descriptor 3, applies the network sandbox, then serves until the browser
/// closes the socket. Run it before any thread starts.
pub fn run_network_helper() -> io::Result<()> {
    let stream = aries_sandbox::helper_socket(HELPER_FD)?;
    let cache = helper_arg("--cache-dir=");
    let policy = aries_sandbox::network_helper_policy(cache.as_deref().map(Path::new));
    let report = aries_sandbox::apply(&policy);
    eprintln!("aries: network helper sandbox {}", report.summary());
    serve(stream).map_err(|error| io::Error::other(error.to_string()))
}

/// Value of a `--name=value` argument given to this helper.
pub fn helper_arg(prefix: &str) -> Option<String> {
    std::env::args().find_map(|argument| argument.strip_prefix(prefix).map(str::to_owned))
}

/// The helper's main loop. Public so tests can run it on a socket pair.
pub fn serve(stream: UnixStream) -> Result<(), IpcError> {
    let mut reader = Channel::new(stream.try_clone()?);
    // Requests are small; they must never be able to make the helper allocate much.
    reader.set_max_frame(16 * 1024 * 1024);
    let mut writer = Channel::new(stream);
    let (events, outgoing) = mpsc::sync_channel::<FromHelper>(64);
    let writer_thread = std::thread::Builder::new()
        .name("aries-net-writer".into())
        .spawn(move || {
            for event in outgoing {
                if writer.send(&event).is_err() {
                    break;
                }
            }
        })
        .map_err(IpcError::Io)?;
    let cancels: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>> = Arc::default();
    let active = Arc::new(AtomicUsize::new(0));
    let mut broker_started = false;
    loop {
        let (message, mut fds) = match reader.recv_with_fds::<ToHelper>() {
            Ok(received) => received,
            // The browser closed the socket: cancel everything and leave.
            Err(IpcError::Closed) => break,
            Err(error) => return Err(error),
        };
        match message {
            ToHelper::ServeBroker => {
                if broker_started || fds.len() != 1 {
                    continue;
                }
                broker_started = true;
                let listener = fds.remove(0);
                std::thread::Builder::new()
                    .name("aries-net-broker".into())
                    .spawn(move || crate::broker::serve(listener))
                    .map_err(IpcError::Io)?;
            }
            ToHelper::Fetch { id, request } => {
                if active.fetch_add(1, Ordering::SeqCst) >= HELPER_MAX_ACTIVE {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let _ = events.send(FromHelper::Failed { id, message: "network helper is busy".into() });
                    continue;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                if let Ok(mut map) = cancels.lock() {
                    map.insert(id, cancel.clone());
                }
                let spawned = std::thread::Builder::new().name("aries-net-fetch".into()).spawn({
                    let events = events.clone();
                    let cancels = cancels.clone();
                    let active = active.clone();
                    move || {
                        let outcome = run_fetch(id, &request, &cancel, &events);
                        let last = match outcome {
                            Ok(final_url) => FromHelper::Done { id, final_url },
                            Err(message) => FromHelper::Failed { id, message },
                        };
                        let _ = events.send(last);
                        if let Ok(mut map) = cancels.lock() {
                            map.remove(&id);
                        }
                        active.fetch_sub(1, Ordering::SeqCst);
                    }
                });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let _ = events.send(FromHelper::Failed { id, message: "could not start a fetch thread".into() });
                }
            }
            ToHelper::Cancel { id } => {
                if let Ok(map) = cancels.lock()
                    && let Some(flag) = map.get(&id)
                {
                    flag.store(true, Ordering::SeqCst);
                }
            }
        }
    }
    if let Ok(map) = cancels.lock() {
        for flag in map.values() {
            flag.store(true, Ordering::SeqCst);
        }
    }
    drop(events);
    let _ = writer_thread.join();
    Ok(())
}

struct HeadState {
    status: u32,
    headers: Vec<(String, String)>,
    sent: bool,
}

fn is_redirect_status(status: u32) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Runs one fetch, following redirects itself so every hop is checked to be
/// http or https. Returns the final URL.
fn run_fetch(
    id: u64,
    request: &NetRequest,
    cancel: &AtomicBool,
    events: &mpsc::SyncSender<FromHelper>,
) -> Result<String, String> {
    let method = request.method.to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "PATCH" | "OPTIONS") {
        return Err(format!("method {method} is not allowed"));
    }
    if request.headers.len() > MAX_HEADERS
        || request.headers.iter().any(|(name, value)| !header_is_safe(name, value))
    {
        return Err("bad request headers".into());
    }
    let mut url = Url::parse(&request.url).map_err(|error| format!("bad URL: {error}"))?;
    let mut method = method;
    let mut body = request.body.clone();
    let mut headers = request.headers.clone();
    let timeout = Duration::from_millis(u64::from(request.timeout_ms.clamp(1000, MAX_TIMEOUT_MS)));
    let deadline = Instant::now() + timeout;
    for _hop in 0..=MAX_REDIRECTS {
        if !is_http(&url) {
            return Err(format!("scheme {} is not allowed", url.scheme()));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timed out".into());
        }
        let state = RefCell::new(HeadState { status: 0, headers: Vec::new(), sent: false });
        let total = Cell::new(0u64);
        let followed = request.follow_redirects;
        let hop_result = fetch_once(id, &url, &method, &headers, &body, left, cancel, events, &state, &total, request.max_body, followed);
        hop_result?;
        let state = state.into_inner();
        let location = state
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map(|(_, value)| value.clone());
        match location {
            Some(location) if followed && is_redirect_status(state.status) => {
                let next = url.join(&location).map_err(|error| format!("bad redirect: {error}"))?;
                // Credentials never follow a redirect to another origin.
                if next.origin() != url.origin() {
                    headers.retain(|(name, _)| {
                        !["authorization", "cookie", "proxy-authorization"]
                            .iter()
                            .any(|secret| name.eq_ignore_ascii_case(secret))
                    });
                }
                // 303, and 301/302 after POST, turn into GET without a body.
                if state.status == 303 || (matches!(state.status, 301 | 302) && method == "POST") {
                    if method != "HEAD" {
                        method = "GET".into();
                    }
                    body.clear();
                }
                url = next;
            }
            _ => {
                if !state.sent {
                    // No body arrived: the head still has to be reported.
                    send_head(id, &state, events)?;
                }
                return Ok(url.to_string());
            }
        }
    }
    Err("too many redirects".into())
}

fn send_head(id: u64, state: &HeadState, events: &mpsc::SyncSender<FromHelper>) -> Result<(), String> {
    events
        .send(FromHelper::Head { id, status: state.status, headers: state.headers.clone() })
        .map_err(|_| "browser went away".to_string())
}

#[allow(clippy::too_many_arguments)]
fn fetch_once(
    id: u64,
    url: &Url,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout: Duration,
    cancel: &AtomicBool,
    events: &mpsc::SyncSender<FromHelper>,
    state: &RefCell<HeadState>,
    total: &Cell<u64>,
    max_body: u64,
    follow: bool,
) -> Result<(), String> {
    let mut easy = curl::easy::Easy::new();
    let fail = |error: curl::Error| error.to_string();
    easy.url(url.as_str()).map_err(fail)?;
    easy.follow_location(false).map_err(fail)?;
    easy.connect_timeout(Duration::from_secs(15)).map_err(fail)?;
    easy.timeout(timeout).map_err(fail)?;
    easy.progress(true).map_err(fail)?;
    match method {
        "GET" => {}
        "HEAD" => easy.nobody(true).map_err(fail)?,
        other => easy.custom_request(other).map_err(fail)?,
    }
    if !body.is_empty() {
        easy.post(true).map_err(fail)?;
        easy.post_fields_copy(body).map_err(fail)?;
    }
    let mut list = curl::easy::List::new();
    for (name, value) in headers {
        list.append(&format!("{name}: {value}")).map_err(fail)?;
    }
    easy.http_headers(list).map_err(fail)?;
    let mut sink_failed = false;
    let result = {
        let mut transfer = easy.transfer();
        transfer
            .header_function(|line| {
                let text = String::from_utf8_lossy(line);
                let text = text.trim_end_matches(['\r', '\n']);
                let mut head = state.borrow_mut();
                if text.starts_with("HTTP/") {
                    // A new response (after a proxy or interim reply): start over.
                    head.status = text.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
                    head.headers.clear();
                } else if let Some((name, value)) = text.split_once(':')
                    && head.headers.len() < MAX_HEADERS
                    && value.len() <= MAX_HEADER_BYTES
                {
                    head.headers.push((name.trim().to_owned(), value.trim().to_owned()));
                }
                true
            })
            .map_err(fail)?;
        transfer
            .write_function(|chunk| {
                let mut head = state.borrow_mut();
                let location = head.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("location"));
                if follow && location && is_redirect_status(head.status) {
                    // The body of a redirect is dropped.
                    return Ok(chunk.len());
                }
                if cancel.load(Ordering::Relaxed) {
                    return Ok(0);
                }
                if !head.sent {
                    head.sent = true;
                    if send_head(id, &head, events).is_err() {
                        sink_failed = true;
                        return Ok(0);
                    }
                }
                total.set(total.get() + chunk.len() as u64);
                if total.get() > max_body {
                    return Ok(0);
                }
                let message = FromHelper::Chunk { id, data: Bytes(chunk.to_vec()) };
                if events.send(message).is_err() {
                    sink_failed = true;
                    return Ok(0);
                }
                Ok(chunk.len())
            })
            .map_err(fail)?;
        transfer
            .progress_function(|_, _, _, _| !cancel.load(Ordering::Relaxed))
            .map_err(fail)?;
        transfer.perform()
    };
    if cancel.load(Ordering::SeqCst) {
        return Err("cancelled".into());
    }
    if sink_failed {
        return Err("browser went away".into());
    }
    if total.get() > max_body {
        return Err("response body is too large".into());
    }
    result.map_err(|error| error.to_string())
}

// ---- Browser side ------------------------------------------------------------

enum Message {
    Event(FromHelper),
    /// The helper process or its socket is gone.
    Died,
}

struct Shared {
    pending: Mutex<HashMap<u64, mpsc::Sender<Message>>>,
    dead: AtomicBool,
}

struct Conn {
    helper: Mutex<HelperProcess>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct ClientState {
    conn: Option<Arc<Conn>>,
    failures: u32,
}

/// How a streamed fetch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetOutcome {
    Done { final_url: String },
    Failed(String),
    /// The helper is off, busy or broken before anything was received: the
    /// caller should fetch in process.
    Unavailable,
}

/// A whole response held in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetResponse {
    pub status: u32,
    pub final_url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The browser's handle to the network helper. Cheap to share: keep one in a `static`.
pub struct NetClient {
    state: Mutex<ClientState>,
    next_id: AtomicU64,
    inflight: AtomicUsize,
    cache_dir: Mutex<Option<String>>,
}

impl Default for NetClient {
    fn default() -> Self {
        Self::new()
    }
}

impl NetClient {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(ClientState { conn: None, failures: 0 }),
            next_id: AtomicU64::new(1),
            inflight: AtomicUsize::new(0),
            cache_dir: Mutex::new(None),
        }
    }

    /// The folder the helper may write to (passed on its next start).
    pub fn set_cache_dir(&self, dir: &Path) {
        if let Ok(mut slot) = self.cache_dir.lock() {
            *slot = Some(dir.display().to_string());
        }
    }

    fn connection(&self) -> Option<Arc<Conn>> {
        let mut state = self.state.lock().ok()?;
        if state.failures >= MAX_FAILURES {
            return None;
        }
        if let Some(conn) = &state.conn
            && !conn.shared.dead.load(Ordering::SeqCst)
        {
            return Some(conn.clone());
        }
        state.conn = None;
        let mut arguments = Vec::new();
        if let Some(dir) = self.cache_dir.lock().ok().and_then(|slot| slot.clone()) {
            arguments.push(format!("--cache-dir={dir}"));
        }
        // No read timeout: the reader thread waits for events indefinitely.
        let helper = match spawn_helper("network", &arguments, None) {
            Ok(helper) => helper,
            Err(error) => {
                state.failures += 1;
                eprintln!("aries: network helper did not start: {error}");
                return None;
            }
        };
        let _ = helper.channel.stream().set_write_timeout(Some(Duration::from_secs(10)));
        let mut reader = match helper.channel.try_clone() {
            Ok(reader) => reader,
            Err(_) => {
                state.failures += 1;
                return None;
            }
        };
        reader.set_max_frame(MAX_REPLY_FRAME);
        let shared = Arc::new(Shared { pending: Mutex::default(), dead: AtomicBool::new(false) });
        let for_thread = shared.clone();
        let spawned = std::thread::Builder::new().name("aries-net-reader".into()).spawn(move || {
            while let Ok(event) = reader.recv::<FromHelper>() {
                let id = event.id();
                let finished = matches!(event, FromHelper::Done { .. } | FromHelper::Failed { .. });
                let Ok(mut pending) = for_thread.pending.lock() else { break };
                if let Some(sender) = pending.get(&id) {
                    let _ = sender.send(Message::Event(event));
                    if finished {
                        pending.remove(&id);
                    }
                }
            }
            for_thread.dead.store(true, Ordering::SeqCst);
            if let Ok(mut pending) = for_thread.pending.lock() {
                for (_, sender) in pending.drain() {
                    let _ = sender.send(Message::Died);
                }
            }
        });
        if spawned.is_err() {
            state.failures += 1;
            return None;
        }
        let conn = Arc::new(Conn { helper: Mutex::new(helper), shared });
        state.conn = Some(conn.clone());
        Some(conn)
    }

    fn note_failure(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.failures += 1;
            // Dropping the connection kills the helper; the next fetch starts a new one.
            state.conn = None;
        }
    }

    fn note_success(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.failures = 0;
        }
    }

    /// Fetches `request`, handing the status line and body to the callbacks
    /// as they arrive. `on_chunk` returns `false` to stop early. `cancel` is
    /// polled while waiting.
    pub fn fetch_stream(
        &self,
        request: &NetRequest,
        cancel: Option<&AtomicBool>,
        on_head: &mut dyn FnMut(u32, &[(String, String)]),
        on_chunk: &mut dyn FnMut(&[u8]) -> bool,
    ) -> NetOutcome {
        if self.inflight.fetch_add(1, Ordering::SeqCst) >= CLIENT_MAX_INFLIGHT {
            self.inflight.fetch_sub(1, Ordering::SeqCst);
            return NetOutcome::Unavailable;
        }
        let outcome = self.fetch_inner(request, cancel, on_head, on_chunk);
        self.inflight.fetch_sub(1, Ordering::SeqCst);
        outcome
    }

    fn fetch_inner(
        &self,
        request: &NetRequest,
        cancel: Option<&AtomicBool>,
        on_head: &mut dyn FnMut(u32, &[(String, String)]),
        on_chunk: &mut dyn FnMut(&[u8]) -> bool,
    ) -> NetOutcome {
        // Cheap checks the helper repeats: the browser never relies on that.
        match Url::parse(&request.url) {
            Ok(url) if is_http(&url) => {}
            Ok(url) => return NetOutcome::Failed(format!("scheme {} is not allowed", url.scheme())),
            Err(error) => return NetOutcome::Failed(format!("bad URL: {error}")),
        }
        let Some(conn) = self.connection() else {
            return NetOutcome::Unavailable;
        };
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = mpsc::channel();
        match conn.shared.pending.lock() {
            Ok(mut pending) => {
                pending.insert(id, sender);
            }
            Err(_) => return NetOutcome::Unavailable,
        }
        let sent = conn
            .helper
            .lock()
            .map_err(|_| ())
            .and_then(|mut helper| {
                helper.channel.send(&ToHelper::Fetch { id, request: request.clone() }).map_err(|_| ())
            });
        if sent.is_err() {
            self.forget(&conn, id);
            self.note_failure();
            return NetOutcome::Unavailable;
        }
        let overall = Duration::from_millis(u64::from(request.timeout_ms.clamp(1000, MAX_TIMEOUT_MS))) + Duration::from_secs(5);
        let deadline = Instant::now() + overall;
        let max_body = request.max_body;
        let mut received = 0u64;
        let mut head_seen = false;
        // Replay is only safe for requests without side effects.
        let replayable = matches!(request.method.to_ascii_uppercase().as_str(), "GET" | "HEAD");
        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                self.cancel(&conn, id);
                return NetOutcome::Failed("cancelled".into());
            }
            if Instant::now() >= deadline {
                self.cancel(&conn, id);
                return NetOutcome::Failed("timed out".into());
            }
            let message = match receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(message) => message,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => Message::Died,
            };
            match message {
                Message::Died => {
                    self.note_failure();
                    return if !head_seen && replayable {
                        NetOutcome::Unavailable
                    } else {
                        NetOutcome::Failed("network helper stopped".into())
                    };
                }
                Message::Event(FromHelper::Head { status, headers, .. }) => {
                    // Never trust the helper's numbers.
                    if head_seen || !(100..=599).contains(&status) || headers.len() > MAX_HEADERS {
                        self.cancel(&conn, id);
                        self.note_failure();
                        return NetOutcome::Failed("network helper sent a bad response head".into());
                    }
                    head_seen = true;
                    on_head(status, &headers);
                }
                Message::Event(FromHelper::Chunk { data, .. }) => {
                    received += data.0.len() as u64;
                    if !head_seen || received > max_body {
                        self.cancel(&conn, id);
                        self.note_failure();
                        return NetOutcome::Failed("network helper sent an unexpected body".into());
                    }
                    if !on_chunk(&data.0) {
                        self.cancel(&conn, id);
                        self.note_success();
                        return NetOutcome::Failed("stopped by the caller".into());
                    }
                }
                Message::Event(FromHelper::Done { final_url, .. }) => {
                    self.note_success();
                    return NetOutcome::Done { final_url };
                }
                Message::Event(FromHelper::Failed { message, .. }) => {
                    // The helper answered; the request itself failed.
                    self.note_success();
                    return NetOutcome::Failed(message);
                }
            }
        }
    }

    fn forget(&self, conn: &Conn, id: u64) {
        if let Ok(mut pending) = conn.shared.pending.lock() {
            pending.remove(&id);
        }
    }

    fn cancel(&self, conn: &Conn, id: u64) {
        self.forget(conn, id);
        if let Ok(mut helper) = conn.helper.lock() {
            let _ = helper.channel.send(&ToHelper::Cancel { id });
        }
    }

    /// Fetches a whole response into memory. `Unavailable` means "use curl yourself".
    pub fn fetch(&self, request: &NetRequest, cancel: Option<&AtomicBool>) -> Result<NetResponse, NetOutcome> {
        let mut status = 0;
        let mut headers = Vec::new();
        let mut body = Vec::new();
        let limit = request.max_body as usize;
        let outcome = self.fetch_stream(
            request,
            cancel,
            &mut |code, list| {
                status = code;
                headers = list.to_vec();
            },
            &mut |chunk| {
                body.extend_from_slice(chunk);
                body.len() <= limit
            },
        );
        match outcome {
            NetOutcome::Done { final_url } => Ok(NetResponse { status, final_url, headers, body }),
            other => Err(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let request = ToHelper::Fetch {
            id: 9,
            request: NetRequest {
                method: "POST".into(),
                url: "https://example.com/".into(),
                headers: vec![("Accept".into(), "*/*".into())],
                body: vec![1, 2, 3],
                follow_redirects: true,
                timeout_ms: 5000,
                max_body: 1 << 20,
            },
        };
        assert_eq!(ToHelper::from_bytes(&request.to_bytes()).unwrap(), request);
        let reply = FromHelper::Head { id: 9, status: 200, headers: vec![("A".into(), "b".into())] };
        assert_eq!(FromHelper::from_bytes(&reply.to_bytes()).unwrap(), reply);
        assert!(FromHelper::from_bytes(&[9]).is_err());
    }

    #[test]
    fn helper_refuses_other_schemes() {
        let (events, outgoing) = mpsc::sync_channel(8);
        let cancel = AtomicBool::new(false);
        let request = NetRequest {
            method: "GET".into(),
            url: "file:///etc/passwd".into(),
            timeout_ms: 1000,
            max_body: 1024,
            ..NetRequest::default()
        };
        assert!(run_fetch(1, &request, &cancel, &events).is_err());
        assert!(outgoing.try_recv().is_err());
    }

    #[test]
    fn header_injection_is_refused() {
        assert!(!header_is_safe("X-A", "b\r\nHost: evil"));
        assert!(!header_is_safe("Bad Name", "x"));
        assert!(header_is_safe("Accept", "text/html"));
    }
}
