//! W20: the fetch service in the network helper (`ARIES_NET_PROCESS=2`).
//!
//! The page process keeps `FetchClient`'s API. When the browser installed a
//! connector (`install_connector`), each `FetchClient` starts one network
//! helper on its first eligible request and sends it the whole request; the
//! helper runs the real `aries-fetch` (libcurl, TLS, HTTP parsing, the cookie
//! jar, the HTTP cache, redirects, CORS and CORP checks) and streams the
//! response back. Requests the helper cannot serve run in process (see
//! `Request::remote_blocker` and `FetchConfig::remote_blocker`), and so does
//! everything when no connector is installed or the helper cannot start.
//!
//! Cookies: the helper holds the jar that HTTP uses. The page keeps a mirror
//! (for `document.cookie`, the CookieStore API, DevTools and profile
//! writeback); both sides send every change to the other, so they stay equal.
//!
//! Wire (inside `aries-ipc` frames), page → helper:
//! `Hello { config, cookies }`, `Fetch { id, kind, request }`, `Cancel { id }`,
//! `RedirectAnswer { id, error }`, `Cookie(mutation)`.
//! Helper → page: `Head { id, head }`, `Chunk { id, data }`,
//! `Buffered { id, head, text, bytes }`, `Done { id, error }`,
//! `RedirectCheck { id, url, ordinal }`, `Cookie(mutation)`.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};

use anyhow::{Result, anyhow};
use aries_cookie_jar::{
    BrowserCookieObserver, BrowserCookieStore, SharedBrowserCookieStore, StoredCookie,
    StoredCookieMutation,
};
use aries_ipc::{Bytes, Channel, DecodeError, Decoder, Encoder, IpcError, Wire};
use tokio::sync::{mpsc, oneshot};
use url::Url;

use crate::{
    FetchCancelHandle, FetchClient, FetchConfig, Request, RequestMode, RequestRedirectPolicy,
    Response, ResponseHead, StreamingHtmlResponse, StreamingRawResponse,
    remote_wire::{HeadWire, get_url, put_url},
    request::wire::{decode_request, encode_request},
};

/// Largest message the page accepts from the helper (a buffered body).
const MAX_REPLY_FRAME: usize = 256 * 1024 * 1024;
/// Largest message the helper accepts (an upload).
const MAX_REQUEST_FRAME: usize = 256 * 1024 * 1024;
/// How long the helper waits for the page to answer a redirect check.
const REDIRECT_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

// ---- Protocol ----------------------------------------------------------------------

/// What the page wants back for one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FetchKind {
    /// `fetch_raw_stream_with_cancel`: head, byte chunks, done.
    RawStream = 0,
    /// `fetch_with_cancel` on the buffered path: one materialized `Response`.
    Buffered = 1,
    /// `fetch_html_stream`: head, text chunks, done.
    HtmlStream = 2,
}

impl FetchKind {
    fn from_code(code: u8) -> Result<Self, DecodeError> {
        Ok(match code {
            0 => Self::RawStream,
            1 => Self::Buffered,
            2 => Self::HtmlStream,
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

/// Page → helper. `Fetch` carries the encoded request bytes.
enum ToService {
    Hello { config: Vec<u8>, cookies: Vec<StoredCookie> },
    Fetch { id: u64, kind: FetchKind, request: Vec<u8> },
    Cancel { id: u64 },
    RedirectAnswer { id: u64, error: Option<String> },
    Cookie(StoredCookieMutation),
    /// A page document started (`loading`) or ended its critical load; the
    /// helper mirrors it for the per-page bulk-transfer gate.
    PageGate { page_key: u64, loading: bool },
}

impl Wire for ToService {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Hello { config, cookies } => {
                out.u8(0).bytes(config);
                cookies.encode(out);
            }
            Self::Fetch { id, kind, request } => {
                out.u8(1).u64(*id).u8(*kind as u8).bytes(request);
            }
            Self::Cancel { id } => {
                out.u8(2).u64(*id);
            }
            Self::RedirectAnswer { id, error } => {
                out.u8(3).u64(*id);
                error.encode(out);
            }
            Self::Cookie(mutation) => {
                out.u8(4);
                mutation.encode(out);
            }
            Self::PageGate { page_key, loading } => {
                out.u8(5).u64(*page_key).bool(*loading);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Hello { config: input.bytes()?.to_vec(), cookies: input.get()? },
            1 => Self::Fetch {
                id: input.u64()?,
                kind: FetchKind::from_code(input.u8()?)?,
                request: input.bytes()?.to_vec(),
            },
            2 => Self::Cancel { id: input.u64()? },
            3 => Self::RedirectAnswer { id: input.u64()?, error: input.get()? },
            4 => Self::Cookie(input.get()?),
            5 => Self::PageGate { page_key: input.u64()?, loading: input.bool()? },
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

/// Helper → page.
enum FromService {
    Head { id: u64, head: HeadWire },
    Chunk { id: u64, data: Bytes },
    Buffered { id: u64, head: HeadWire, text: String, bytes: Bytes },
    Done { id: u64, error: Option<String> },
    RedirectCheck { id: u64, url: Url, ordinal: u64 },
    Cookie(StoredCookieMutation),
}

impl Wire for FromService {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Head { id, head } => {
                out.u8(0).u64(*id);
                head.encode(out);
            }
            Self::Chunk { id, data } => {
                out.u8(1).u64(*id);
                data.encode(out);
            }
            Self::Buffered { id, head, text, bytes } => {
                out.u8(2).u64(*id);
                head.encode(out);
                out.str(text);
                bytes.encode(out);
            }
            Self::Done { id, error } => {
                out.u8(3).u64(*id);
                error.encode(out);
            }
            Self::RedirectCheck { id, url, ordinal } => {
                out.u8(4).u64(*id);
                put_url(out, url);
                out.u64(*ordinal);
            }
            Self::Cookie(mutation) => {
                out.u8(5);
                mutation.encode(out);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Head { id: input.u64()?, head: input.get()? },
            1 => Self::Chunk { id: input.u64()?, data: input.get()? },
            2 => Self::Buffered { id: input.u64()?, head: input.get()?, text: input.string()?, bytes: input.get()? },
            3 => Self::Done { id: input.u64()?, error: input.get()? },
            4 => Self::RedirectCheck { id: input.u64()?, url: get_url(input)?, ordinal: input.u64()? },
            5 => Self::Cookie(input.get()?),
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

// ---- Cookie mirroring ------------------------------------------------------------------

thread_local! {
    /// Set while a change from the other process is applied, so it is not sent back.
    static APPLYING_MIRRORED: Cell<bool> = const { Cell::new(false) };
}

fn apply_mirrored(store: &SharedBrowserCookieStore, mutation: StoredCookieMutation) {
    APPLYING_MIRRORED.with(|flag| flag.set(true));
    if let Ok(mut jar) = store.lock() {
        jar.apply_mirrored_mutation(mutation);
    }
    APPLYING_MIRRORED.with(|flag| flag.set(false));
}

/// Sends every local cookie change to the other process.
struct MirrorObserver<F: Fn(StoredCookieMutation) + Send + Sync>(F);

impl<F: Fn(StoredCookieMutation) + Send + Sync> std::fmt::Debug for MirrorObserver<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MirrorObserver")
    }
}

impl<F: Fn(StoredCookieMutation) + Send + Sync> BrowserCookieObserver for MirrorObserver<F> {
    fn changed(&self, change: StoredCookieMutation) {
        if !APPLYING_MIRRORED.with(Cell::get) {
            (self.0)(change);
        }
    }
}

// ---- Page side ----------------------------------------------------------------------------

/// Opens a connection to a new network helper. `cache_dir` is the HTTP cache
/// folder the helper must be allowed to write.
pub type Connector = fn(cache_dir: Option<&str>) -> io::Result<UnixStream>;

static CONNECTOR: OnceLock<Connector> = OnceLock::new();

/// Turns the fetch service on for every `FetchClient` created afterwards.
/// The browser calls this at startup when `ARIES_NET_PROCESS=2`.
pub fn install_connector(connector: Connector) {
    let _ = CONNECTOR.set(connector);
}

/// Whether a connector is installed.
pub fn enabled() -> bool {
    CONNECTOR.get().is_some()
}

enum Pending {
    Raw {
        head: Option<oneshot::Sender<Result<ResponseHead>>>,
        chunks: mpsc::UnboundedSender<Vec<u8>>,
        done: Option<oneshot::Sender<Result<()>>>,
    },
    Html {
        head: Option<oneshot::Sender<Result<ResponseHead>>>,
        chunks: mpsc::UnboundedSender<String>,
        done: Option<oneshot::Sender<Result<()>>>,
    },
    Buffered(Option<oneshot::Sender<Result<Response>>>),
}

struct Requests {
    pending: HashMap<u64, Pending>,
    policies: HashMap<u64, RequestRedirectPolicy>,
}

/// One page-side connection to a network helper.
pub(crate) struct RemoteConnection {
    writer: Mutex<Channel>,
    requests: Mutex<Requests>,
    next_id: AtomicU64,
    dead: AtomicBool,
    /// Page-gate listener feeding this connection; removed when it closes.
    gate_listener: Mutex<Option<u64>>,
}

impl RemoteConnection {
    fn remove_gate_listener(&self) {
        if let Some(id) = self.gate_listener.lock().ok().and_then(|mut id| id.take()) {
            aries_curl::remove_page_gate_listener(id);
        }
    }
}

impl Drop for RemoteConnection {
    fn drop(&mut self) {
        self.remove_gate_listener();
    }
}

impl RemoteConnection {
    /// Starts a helper for `config` and `cookie_store`. `None` when the
    /// configuration cannot be served remotely or the helper cannot start.
    pub(crate) fn connect(config: &FetchConfig, cookie_store: &SharedBrowserCookieStore) -> Option<Arc<Self>> {
        let connector = CONNECTOR.get()?;
        if let Some(reason) = config.remote_blocker() {
            tracing::debug!("network helper not used: {reason}");
            return None;
        }
        let stream = match connector(config.http_cache_dir()) {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("aries: fetch service did not start: {error}");
                return None;
            }
        };
        let mut reader = Channel::new(stream.try_clone().ok()?);
        reader.set_max_frame(MAX_REPLY_FRAME);
        let mut writer = Channel::new(stream);
        writer.set_max_frame(MAX_REQUEST_FRAME);
        let connection = Arc::new(Self {
            writer: Mutex::new(writer),
            requests: Mutex::new(Requests { pending: HashMap::new(), policies: HashMap::new() }),
            next_id: AtomicU64::new(1),
            dead: AtomicBool::new(false),
            gate_listener: Mutex::new(None),
        });
        // The helper starts with this process's cookies; afterwards both sides
        // forward their changes.
        // Changes are queued and written by their own thread: the observer runs
        // with the jar locked and must never wait on the socket.
        let (mirror_tx, mirror_rx) = std_mpsc::channel::<StoredCookieMutation>();
        let for_mirror = Arc::downgrade(&connection);
        std::thread::Builder::new()
            .name("aries-fetch-cookies".into())
            .spawn(move || {
                for mutation in mirror_rx {
                    let Some(connection) = for_mirror.upgrade() else { break };
                    connection.send(&ToService::Cookie(mutation));
                }
            })
            .ok()?;
        let cookies = match cookie_store.lock() {
            Ok(mut jar) => {
                let mirror_tx = Mutex::new(mirror_tx);
                jar.add_mirror_observer(Arc::new(MirrorObserver(move |mutation| {
                    if let Ok(sender) = mirror_tx.lock() {
                        let _ = sender.send(mutation);
                    }
                })));
                jar.cookies()
            }
            Err(error) => {
                eprintln!("aries: fetch service not used, cookie jar unavailable: {error}");
                return None;
            }
        };
        let mut config_bytes = Encoder::new();
        config.encode_wire(&mut config_bytes);
        if !connection.send(&ToService::Hello { config: config_bytes.finish(), cookies }) {
            return None;
        }
        // Mirror the per-page critical-load gate into the helper, whose curl
        // scheduler admits bulk transfers. Written by its own thread so a
        // document's lifecycle step never waits on the socket.
        let (gate_tx, gate_rx) = std_mpsc::channel::<(u64, bool)>();
        for (page_key, count) in aries_curl::critical_page_load_snapshot() {
            for _ in 0..count {
                let _ = gate_tx.send((page_key, true));
            }
        }
        let gate_tx = Mutex::new(gate_tx);
        let listener_id = aries_curl::add_page_gate_listener(Arc::new(move |page_key, loading| {
            if let Ok(sender) = gate_tx.lock() {
                let _ = sender.send((page_key, loading));
            }
        }));
        if let Ok(mut slot) = connection.gate_listener.lock() {
            *slot = Some(listener_id);
        }
        let for_gates = Arc::downgrade(&connection);
        std::thread::Builder::new()
            .name("aries-fetch-page-gate".into())
            .spawn(move || {
                for (page_key, loading) in gate_rx {
                    let Some(connection) = for_gates.upgrade() else { break };
                    if !connection.send(&ToService::PageGate { page_key, loading }) {
                        // Helper gone: stop listening for this connection.
                        connection.remove_gate_listener();
                        break;
                    }
                }
            })
            .ok()?;
        let for_reader = connection.clone();
        let store = cookie_store.clone();
        std::thread::Builder::new()
            .name("aries-fetch-remote".into())
            .spawn(move || for_reader.read_loop(reader, store))
            .ok()?;
        Some(connection)
    }

    fn send(&self, message: &ToService) -> bool {
        if self.dead.load(Ordering::SeqCst) {
            return false;
        }
        let sent = self.writer.lock().map(|mut writer| writer.send(message).is_ok()).unwrap_or(false);
        if !sent {
            self.dead.store(true, Ordering::SeqCst);
        }
        sent
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }

    fn read_loop(self: Arc<Self>, mut reader: Channel, store: SharedBrowserCookieStore) {
        loop {
            let message = match reader.recv::<FromService>() {
                Ok(message) => message,
                Err(IpcError::Closed) => break,
                Err(error) => {
                    eprintln!("aries: fetch service connection failed: {error}");
                    break;
                }
            };
            match message {
                FromService::Cookie(mutation) => apply_mirrored(&store, mutation),
                FromService::RedirectCheck { id, url, ordinal } => {
                    let policy = self.requests.lock().ok().and_then(|requests| requests.policies.get(&id).cloned());
                    let error = match policy {
                        Some(policy) => policy.check_hop(&url, ordinal as usize).err().map(|error| format!("{error:#}")),
                        // A request without a policy never asks; refuse.
                        None => Some("no redirect policy".to_owned()),
                    };
                    self.send(&ToService::RedirectAnswer { id, error });
                }
                FromService::Head { id, head } => {
                    let Ok(mut requests) = self.requests.lock() else { break };
                    match requests.pending.get_mut(&id) {
                        Some(Pending::Raw { head: slot, .. } | Pending::Html { head: slot, .. }) => {
                            if let Some(sender) = slot.take() {
                                let _ = sender.send(Ok(head.0));
                            }
                        }
                        _ => {}
                    }
                }
                FromService::Chunk { id, data } => {
                    let Ok(requests) = self.requests.lock() else { break };
                    match requests.pending.get(&id) {
                        Some(Pending::Raw { chunks, .. }) => {
                            let _ = chunks.send(data.0);
                        }
                        Some(Pending::Html { chunks, .. }) => {
                            let _ = chunks.send(String::from_utf8_lossy(&data.0).into_owned());
                        }
                        _ => {}
                    }
                }
                FromService::Buffered { id, head, text, bytes } => {
                    let pending = self.finish(id);
                    if let Some(Pending::Buffered(Some(sender))) = pending {
                        let _ = sender.send(Ok(Response::from_head_and_body(head.0, text, bytes.0)));
                    }
                }
                FromService::Done { id, error } => {
                    let result = match error {
                        None => Ok(()),
                        Some(message) => Err(anyhow!(message)),
                    };
                    complete(self.finish(id), result);
                }
            }
        }
        // The helper is gone: every waiting request fails.
        self.dead.store(true, Ordering::SeqCst);
        self.remove_gate_listener();
        let pending: Vec<_> = self
            .requests
            .lock()
            .map(|mut requests| {
                requests.policies.clear();
                requests.pending.drain().map(|(_, pending)| pending).collect()
            })
            .unwrap_or_default();
        for pending in pending {
            complete(Some(pending), Err(anyhow!("network helper stopped")));
        }
    }

    fn finish(&self, id: u64) -> Option<Pending> {
        let mut requests = self.requests.lock().ok()?;
        requests.policies.remove(&id);
        requests.pending.remove(&id)
    }

    /// Registers and sends one request. `None` means "run it in process".
    fn start(&self, request: &Request, kind: FetchKind, pending: Pending) -> Option<u64> {
        if !self.is_alive() || request.remote_blocker().is_some() {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        {
            let mut requests = self.requests.lock().ok()?;
            requests.pending.insert(id, pending);
            if let Some(policy) = request.redirect_policy_for_remote() {
                requests.policies.insert(id, policy);
            }
        }
        let mut bytes = Encoder::new();
        encode_request(request, &mut bytes);
        if !self.send(&ToService::Fetch { id, kind, request: bytes.finish() }) {
            self.finish(id);
            return None;
        }
        Some(id)
    }

    /// Sends `Cancel` when `cancel` fires before the request finished.
    fn watch_cancel(self: &Arc<Self>, id: u64, cancel: FetchCancelHandle, finished: oneshot::Receiver<()>) {
        let connection = self.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                tokio::select! {
                    () = cancel.cancelled() => { connection.send(&ToService::Cancel { id }); }
                    _ = finished => {}
                }
            });
        }
    }

    /// Remote `fetch_raw_stream_with_cancel`. `Err(request)` hands the request
    /// back for in-process execution.
    pub(crate) async fn raw_stream(
        self: &Arc<Self>,
        request: Request,
        cancel: FetchCancelHandle,
    ) -> Result<Result<StreamingRawResponse>, Request> {
        let (head_tx, head_rx) = oneshot::channel();
        let (chunk_tx, chunk_rx) = mpsc::unbounded_channel();
        let (done_tx, done_rx) = oneshot::channel();
        let pending = Pending::Raw { head: Some(head_tx), chunks: chunk_tx, done: Some(done_tx) };
        let Some(id) = self.start(&request, FetchKind::RawStream, pending) else {
            return Err(request);
        };
        let (finished_tx, finished_rx) = oneshot::channel();
        self.watch_cancel(id, cancel.clone(), finished_rx);
        let head = match head_rx.await {
            Ok(Ok(head)) => head,
            Ok(Err(error)) => return Ok(Err(error)),
            Err(_) => return Ok(Err(anyhow!("network helper dropped the request"))),
        };
        // Finish watching for cancellation when the body completes.
        let (completion_tx, completion_rx) = oneshot::channel();
        tokio::spawn(async move {
            let result = done_rx.await.unwrap_or_else(|_| Err(anyhow!("network helper dropped the request")));
            let _ = finished_tx.send(());
            let _ = completion_tx.send(result);
        });
        Ok(Ok(StreamingRawResponse::new_with_head(head, chunk_rx, cancel, completion_rx)))
    }

    /// Remote `fetch_html_stream`.
    pub(crate) async fn html_stream(self: &Arc<Self>, request: Request) -> Result<Result<StreamingHtmlResponse>, Request> {
        let (head_tx, head_rx) = oneshot::channel();
        let (chunk_tx, chunk_rx) = mpsc::unbounded_channel();
        let (done_tx, done_rx) = oneshot::channel();
        let pending = Pending::Html { head: Some(head_tx), chunks: chunk_tx, done: Some(done_tx) };
        let Some(id) = self.start(&request, FetchKind::HtmlStream, pending) else {
            return Err(request);
        };
        // Dropping the response cancels this handle, which stops the transfer.
        let cancel = FetchCancelHandle::new();
        let (finished_tx, finished_rx) = oneshot::channel();
        self.watch_cancel(id, cancel.clone(), finished_rx);
        let head = match head_rx.await {
            Ok(Ok(head)) => head,
            Ok(Err(error)) => return Ok(Err(error)),
            Err(_) => return Ok(Err(anyhow!("network helper dropped the request"))),
        };
        let (completion_tx, completion_rx) = oneshot::channel();
        tokio::spawn(async move {
            let result = done_rx.await.unwrap_or_else(|_| Err(anyhow!("network helper dropped the request")));
            let _ = finished_tx.send(());
            let _ = completion_tx.send(result);
        });
        Ok(Ok(StreamingHtmlResponse::new_with_head(head, chunk_rx, cancel, completion_rx)))
    }

    /// Remote buffered `fetch_with_cancel` (manual redirects).
    pub(crate) async fn buffered(
        self: &Arc<Self>,
        request: Request,
        cancel: FetchCancelHandle,
    ) -> Result<Result<Response>, Request> {
        let (response_tx, response_rx) = oneshot::channel();
        let Some(id) = self.start(&request, FetchKind::Buffered, Pending::Buffered(Some(response_tx))) else {
            return Err(request);
        };
        let (finished_tx, finished_rx) = oneshot::channel();
        self.watch_cancel(id, cancel, finished_rx);
        let result = response_rx.await.unwrap_or_else(|_| Err(anyhow!("network helper dropped the request")));
        let _ = finished_tx.send(());
        Ok(result)
    }

    /// Remote `fetch_with_cancel_callback`: the callback runs on a helper thread.
    pub(crate) fn buffered_with_callback(
        self: &Arc<Self>,
        request: Request,
        cancel: FetchCancelHandle,
        callback: Box<dyn FnOnce(Result<Response>) + Send>,
    ) -> Result<(), (Request, Box<dyn FnOnce(Result<Response>) + Send>)> {
        let (response_tx, response_rx) = oneshot::channel();
        let Some(id) = self.start(&request, FetchKind::Buffered, Pending::Buffered(Some(response_tx))) else {
            return Err((request, callback));
        };
        let connection = self.clone();
        let spawned = std::thread::Builder::new().name("aries-fetch-callback".into()).spawn(move || {
            let mut receiver = response_rx;
            let result = loop {
                if cancel.is_cancelled() {
                    connection.send(&ToService::Cancel { id });
                }
                match receiver.try_recv() {
                    Ok(result) => break result,
                    Err(oneshot::error::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
                    Err(oneshot::error::TryRecvError::Closed) => break Err(anyhow!("network helper dropped the request")),
                }
            };
            callback(result);
        });
        if spawned.is_err() {
            // Without a thread the request still completes; its result is dropped.
            tracing::warn!("could not start the remote fetch callback thread");
        }
        Ok(())
    }
}

fn complete(pending: Option<Pending>, result: Result<()>) {
    match pending {
        Some(Pending::Raw { head, done, .. } | Pending::Html { head, done, .. }) => {
            match (head, result) {
                // Failed before any head: the fetch itself failed.
                (Some(head), Err(error)) => {
                    let _ = head.send(Err(error));
                }
                (Some(head), Ok(())) => {
                    let _ = head.send(Err(anyhow!("network helper finished without a response")));
                }
                (None, result) => {
                    if let Some(done) = done {
                        let _ = done.send(result);
                    }
                }
            }
        }
        Some(Pending::Buffered(Some(sender))) => {
            let _ = sender.send(Err(result.err().unwrap_or_else(|| anyhow!("network helper sent no response"))));
        }
        Some(Pending::Buffered(None)) | None => {}
    }
}

// ---- Helper side -------------------------------------------------------------------------

/// Entry point of the fetch service inside the network helper. The caller
/// already applied the sandbox. Returns when the page closes the socket.
pub fn serve_helper(stream: UnixStream) -> io::Result<()> {
    let mut reader = Channel::new(stream.try_clone()?);
    reader.set_max_frame(MAX_REQUEST_FRAME);
    let mut writer = Channel::new(stream);
    writer.set_max_frame(MAX_REPLY_FRAME);
    let writer = Arc::new(Mutex::new(writer));

    // The first message configures the service.
    let (config, cookies) = match reader.recv::<ToService>() {
        Ok(ToService::Hello { config, cookies }) => {
            let mut input = Decoder::new(&config);
            let config = FetchConfig::decode_wire(&mut input)
                .map_err(|error| io::Error::other(error.to_string()))?;
            (config, cookies)
        }
        Ok(_) => return Err(io::Error::other("fetch service: expected Hello")),
        Err(error) => return Err(io::Error::other(error.to_string())),
    };
    let jar = BrowserCookieStore::from_persisted(cookies.clone()).unwrap_or_else(|_| {
        // Fall back to the ordinary insertion path for snapshots the strict
        // restore refuses (for example cookies that expired in transit).
        let mut jar = BrowserCookieStore::default();
        for cookie in cookies {
            let _ = jar.upsert_with_request_url_report(cookie, None, aries_cookie_jar::CookieSource::Cdp);
        }
        jar
    });
    let cookie_store = jar.into_shared();
    {
        // Queued and written by their own thread (the observer holds the jar lock).
        let (mirror_tx, mirror_rx) = std_mpsc::channel::<StoredCookieMutation>();
        let writer = writer.clone();
        std::thread::Builder::new().name("aries-fetch-service-cookies".into()).spawn(move || {
            for mutation in mirror_rx {
                send(&writer, &FromService::Cookie(mutation));
            }
        })?;
        if let Ok(mut jar) = cookie_store.lock() {
            let mirror_tx = Mutex::new(mirror_tx);
            jar.add_mirror_observer(Arc::new(MirrorObserver(move |mutation| {
                if let Ok(sender) = mirror_tx.lock() {
                    let _ = sender.send(mutation);
                }
            })));
        }
    }

    // Redirect checks wait for the page's answer on these channels.
    let answers: Arc<Mutex<HashMap<u64, std_mpsc::Sender<Option<String>>>>> = Arc::default();
    let (to_loop, mut from_reader) = mpsc::unbounded_channel::<ToService>();
    // Mirrored page gates; dropped (released) when the page side disconnects.
    let page_gates: Arc<parking_lot::Mutex<HashMap<u64, Vec<aries_curl::CriticalPageLoadGuard>>>> =
        Arc::default();
    {
        let answers = answers.clone();
        let page_gates = page_gates.clone();
        let store = cookie_store.clone();
        std::thread::Builder::new().name("aries-fetch-service-reader".into()).spawn(move || {
            loop {
                match reader.recv::<ToService>() {
                    Ok(ToService::RedirectAnswer { id, error }) => {
                        if let Some(sender) = answers.lock().ok().and_then(|map| map.get(&id).cloned()) {
                            let _ = sender.send(error);
                        }
                    }
                    Ok(ToService::Cookie(mutation)) => apply_mirrored(&store, mutation),
                    Ok(ToService::PageGate { page_key, loading }) => {
                        let mut guards = page_gates.lock();
                        if loading {
                            guards
                                .entry(page_key)
                                .or_default()
                                .push(aries_curl::begin_critical_page_load(page_key));
                        } else if let Some(list) = guards.get_mut(&page_key) {
                            list.pop();
                            if list.is_empty() {
                                guards.remove(&page_key);
                            }
                        }
                    }
                    Ok(message) => {
                        if to_loop.send(message).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        })?;
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async move {
        let client = FetchClient::new(&config, cookie_store);
        let handle = client.handle();
        let web_security_disabled = config.web_security_disabled();
        let running: Rc<RefCell<HashMap<u64, (FetchCancelHandle, tokio::task::AbortHandle)>>> = Rc::default();
        while let Some(message) = from_reader.recv().await {
            match message {
                ToService::Fetch { id, kind, request } => {
                    let mut input = Decoder::new(&request);
                    let decoded = decode_request(&mut input).and_then(|decoded| input.finish().map(|()| decoded));
                    let (mut request, has_policy) = match decoded {
                        Ok(decoded) => decoded,
                        Err(error) => {
                            send(&writer, &FromService::Done { id, error: Some(format!("bad request: {error}")) });
                            continue;
                        }
                    };
                    if has_policy {
                        request = request.with_redirect_policy(redirect_round_trip(id, writer.clone(), answers.clone()));
                    }
                    let cancel = FetchCancelHandle::new();
                    let task = tokio::task::spawn_local(run_fetch(
                        id,
                        kind,
                        request,
                        handle.clone(),
                        cancel.clone(),
                        writer.clone(),
                        web_security_disabled,
                        running.clone(),
                        answers.clone(),
                    ));
                    running.borrow_mut().insert(id, (cancel, task.abort_handle()));
                }
                ToService::Cancel { id } => {
                    if let Some((cancel, abort)) = running.borrow_mut().remove(&id) {
                        cancel.cancel();
                        abort.abort();
                        send(&writer, &FromService::Done { id, error: Some(crate::NET_ERR_ABORTED_ERROR_TEXT.to_owned()) });
                    }
                }
                // Hello twice, or answers/cookies routed by the reader thread.
                ToService::Hello { .. }
                | ToService::RedirectAnswer { .. }
                | ToService::Cookie(_)
                | ToService::PageGate { .. } => {}
            }
        }
        // Page closed: stop every transfer.
        for (_, (cancel, abort)) in running.borrow_mut().drain() {
            cancel.cancel();
            abort.abort();
        }
        drop(client);
    });
    Ok(())
}

fn send(writer: &Mutex<Channel>, message: &FromService) {
    if let Ok(mut writer) = writer.lock() {
        let _ = writer.send(message);
    }
}

/// A redirect policy that asks the page (which holds the real one) and waits.
fn redirect_round_trip(
    id: u64,
    writer: Arc<Mutex<Channel>>,
    answers: Arc<Mutex<HashMap<u64, std_mpsc::Sender<Option<String>>>>>,
) -> RequestRedirectPolicy {
    RequestRedirectPolicy::new(move |url, ordinal| {
        let (sender, receiver) = std_mpsc::channel();
        if let Ok(mut map) = answers.lock() {
            map.insert(id, sender);
        }
        send(&writer, &FromService::RedirectCheck { id, url: url.clone(), ordinal: ordinal as u64 });
        let answer = receiver.recv_timeout(REDIRECT_CHECK_TIMEOUT);
        if let Ok(mut map) = answers.lock() {
            map.remove(&id);
        }
        match answer {
            Ok(None) => Ok(()),
            Ok(Some(message)) => Err(anyhow!(message)),
            Err(_) => Err(anyhow!("the page did not answer the redirect check")),
        }
    })
}

/// CORS and CORP, enforced here so a compromised page process never receives
/// a cross-origin body it may not read (the page checks again on its side).
fn check_response(request: &Request, head: &ResponseHead, web_security_disabled: bool) -> Result<(), String> {
    if web_security_disabled {
        return Ok(());
    }
    if request.request_mode == RequestMode::Cors
        && let Some(origin) = request.request_origin()
    {
        crate::validate_cors_response_chain(origin.clone(), head, request.credentials_mode, false)
            .map_err(|error| format!("CORS: {error}"))?;
    }
    if request.request_mode == RequestMode::NoCors {
        request
            .validate_cross_origin_resource_policy_for_url(&head.final_url, &head.headers)
            .map_err(|error| format!("Cross-Origin-Resource-Policy: {error}"))?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_fetch(
    id: u64,
    kind: FetchKind,
    request: Request,
    client: crate::FetchClientHandle,
    cancel: FetchCancelHandle,
    writer: Arc<Mutex<Channel>>,
    web_security_disabled: bool,
    running: Rc<RefCell<HashMap<u64, (FetchCancelHandle, tokio::task::AbortHandle)>>>,
    answers: Arc<Mutex<HashMap<u64, std_mpsc::Sender<Option<String>>>>>,
) {
    let checked = request.clone();
    let error = match kind {
        FetchKind::RawStream => match client.fetch_raw_stream_local(request, cancel).await {
            Ok(mut response) => {
                let head = response.head();
                if let Err(error) = check_response(&checked, &head, web_security_disabled) {
                    Some(error)
                } else {
                    send(&writer, &FromService::Head { id, head: HeadWire(head) });
                    while let Some(chunk) = response.next_chunk().await {
                        send(&writer, &FromService::Chunk { id, data: Bytes(chunk) });
                    }
                    response.finish().await.err().map(|error| format!("{error:#}"))
                }
            }
            Err(error) => Some(format!("{error:#}")),
        },
        FetchKind::HtmlStream => match client.fetch_html_stream_local(request).await {
            Ok(mut response) => {
                let head = ResponseHead {
                    final_url: response.final_url.clone(),
                    status: response.status,
                    status_text: response.status_text.clone(),
                    headers: response.headers.clone(),
                    request_cookie_report: None,
                    cookie_set_reports: Vec::new(),
                    redirected: response.redirected,
                    redirect_chain: response.redirect_chain.clone(),
                    from_cache: response.from_cache,
                    cache_state: response.cache_state,
                    negotiated_http_version: response.negotiated_http_version,
                };
                if let Err(error) = check_response(&checked, &head, web_security_disabled) {
                    Some(error)
                } else {
                    send(&writer, &FromService::Head { id, head: HeadWire(head) });
                    while let Some(chunk) = response.next_chunk().await {
                        send(&writer, &FromService::Chunk { id, data: Bytes(chunk.into_bytes()) });
                    }
                    response.finish().await.err().map(|error| format!("{error:#}"))
                }
            }
            Err(error) => Some(format!("{error:#}")),
        },
        FetchKind::Buffered => match client.fetch_with_cancel_local(request, cancel).await {
            Ok(response) => {
                let (head, text, bytes) = response.into_parts();
                match check_response(&checked, &head, web_security_disabled) {
                    Err(error) => Some(error),
                    Ok(()) => {
                        send(&writer, &FromService::Buffered { id, head: HeadWire(head), text, bytes: Bytes(bytes) });
                        running.borrow_mut().remove(&id);
                        if let Ok(mut map) = answers.lock() {
                            map.remove(&id);
                        }
                        return;
                    }
                }
            }
            Err(error) => Some(format!("{error:#}")),
        },
    };
    running.borrow_mut().remove(&id);
    if let Ok(mut map) = answers.lock() {
        map.remove(&id);
    }
    send(&writer, &FromService::Done { id, error });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let message = ToService::Fetch { id: 4, kind: FetchKind::HtmlStream, request: vec![1, 2] };
        match ToService::from_bytes(&message.to_bytes()).unwrap() {
            ToService::Fetch { id, kind, request } => {
                assert_eq!((id, kind, request), (4, FetchKind::HtmlStream, vec![1, 2]));
            }
            _ => panic!("wrong message"),
        }
        let reply = FromService::Done { id: 4, error: Some("x".into()) };
        assert!(matches!(FromService::from_bytes(&reply.to_bytes()).unwrap(), FromService::Done { id: 4, .. }));
        assert!(FromService::from_bytes(&[9]).is_err());
    }
}
