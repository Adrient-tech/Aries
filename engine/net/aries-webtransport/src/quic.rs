//! HTTP/3 + QUIC backend on `wtransport`.
//!
//! One tokio task per direction of every stream, one task per accept loop,
//! one for datagrams and one that owns the session. Results flow to the page
//! through the client's event queue; nothing here calls back into scripts.

use crate::{
    Client, CommandError, ConnectParams, DatagramOutcome, Event, MAX_PENDING_OPENS_PER_SESSION,
    MAX_STREAMS_PER_SESSION, OPEN_SESSIONS, Reliability, Stats, codes,
};
use parking_lot::Mutex;
use std::{
    any::Any,
    collections::HashMap,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use wtransport::{
    ClientConfig, Connection, Endpoint, RecvStream, SendStream, VarInt,
    endpoint::ConnectOptions,
    error::{ConnectingError, ConnectionError, SendDatagramError, StreamReadError, StreamWriteError},
    tls::Sha256Digest,
};

pub(crate) const AVAILABLE: bool = true;

const KEEP_ALIVE: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_BUFFER: usize = 64 * 1024;

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("aries-webtransport")
            .enable_all()
            .build()
            .expect("the WebTransport runtime must start")
    });
    &RUNTIME
}

enum SendOp {
    Write { request: u32, bytes: Vec<u8> },
    Finish,
    Reset(u8),
    Priority(i32),
}

#[derive(Default)]
struct StreamHandle {
    send: Option<mpsc::UnboundedSender<SendOp>>,
    stop: Option<oneshot::Sender<u8>>,
}

#[derive(Default)]
struct Inner {
    conn: Option<Connection>,
    task: Option<tokio::task::AbortHandle>,
    streams: HashMap<u32, StreamHandle>,
    next_stream: u32,
    pending_opens: usize,
    ready: bool,
    finished: bool,
    local_close: Option<(u32, String)>,
}

pub(crate) struct Session {
    id: u32,
    client: Arc<Client>,
    inner: Mutex<Inner>,
    dropped_incoming: AtomicU64,
    min_rtt_us: AtomicU64,
    rtt_variation_us: AtomicU64,
    last_rtt_us: AtomicU64,
}

struct Registered {
    id: u32,
    send_rx: Option<mpsc::UnboundedReceiver<SendOp>>,
    stop_rx: Option<oneshot::Receiver<u8>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        OPEN_SESSIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Session {
    pub(crate) fn new(id: u32, client: Arc<Client>) -> Self {
        Self {
            id,
            client,
            inner: Mutex::new(Inner { next_stream: 1, ..Inner::default() }),
            dropped_incoming: AtomicU64::new(0),
            min_rtt_us: AtomicU64::new(u64::MAX),
            rtt_variation_us: AtomicU64::new(0),
            last_rtt_us: AtomicU64::new(0),
        }
    }

    /// Queues an event unless the session already reported its end.
    fn emit(&self, event: Event) {
        if self.inner.lock().finished {
            return;
        }
        if matches!(event, Event::Datagram { .. }) && self.client.datagram_backlog_full() {
            self.dropped_incoming.fetch_add(1, Ordering::Relaxed);
        }
        self.client.push(event);
    }

    /// Reports the end of the session (once), drops every stream handle so the
    /// stream tasks stop, and forgets the session in its client.
    fn finish_with(&self, event: Event) {
        let handles = {
            let mut inner = self.inner.lock();
            if inner.finished {
                return;
            }
            inner.finished = true;
            inner.conn = None;
            std::mem::take(&mut inner.streams)
        };
        self.client.push(event);
        self.client.remove_session(self.id);
        drop(handles);
    }

    fn connection(&self) -> Option<Connection> {
        self.inner.lock().conn.clone()
    }

    fn register(&self, has_send: bool, has_recv: bool) -> Option<Registered> {
        let mut inner = self.inner.lock();
        if inner.finished || inner.streams.len() >= MAX_STREAMS_PER_SESSION {
            return None;
        }
        let id = inner.next_stream;
        inner.next_stream = inner.next_stream.wrapping_add(1).max(1);
        let mut handle = StreamHandle::default();
        let send_rx = has_send.then(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            handle.send = Some(tx);
            rx
        });
        let stop_rx = has_recv.then(|| {
            let (tx, rx) = oneshot::channel();
            handle.stop = Some(tx);
            rx
        });
        inner.streams.insert(id, handle);
        Some(Registered { id, send_rx, stop_rx })
    }

    fn start_stream_tasks(
        self: &Arc<Self>,
        registered: Registered,
        send: Option<SendStream>,
        recv: Option<RecvStream>,
    ) {
        if let (Some(send), Some(rx)) = (send, registered.send_rx) {
            runtime().spawn(send_task(self.clone(), registered.id, send, rx));
        }
        if let (Some(recv), Some(stop)) = (recv, registered.stop_rx) {
            runtime().spawn(recv_task(self.clone(), registered.id, recv, stop));
        }
    }

    fn end_send(&self, stream: u32) {
        let mut inner = self.inner.lock();
        if let Some(handle) = inner.streams.get_mut(&stream) {
            handle.send = None;
            if handle.stop.is_none() {
                inner.streams.remove(&stream);
            }
        }
    }

    fn end_recv(&self, stream: u32) {
        let mut inner = self.inner.lock();
        if let Some(handle) = inner.streams.get_mut(&stream) {
            handle.stop = None;
            if handle.send.is_none() {
                inner.streams.remove(&stream);
            }
        }
    }

    fn send_op(&self, stream: u32, op: SendOp) -> Result<(), CommandError> {
        let inner = self.inner.lock();
        let handle = inner.streams.get(&stream).ok_or(CommandError::UnknownStream)?;
        let tx = handle.send.as_ref().ok_or(CommandError::Closed)?;
        tx.send(op).map_err(|_| CommandError::Closed)
    }

    pub(crate) fn open_stream(
        self: &Arc<Self>,
        bidirectional: bool,
        request: u32,
        send_order: i32,
    ) -> Result<(), CommandError> {
        {
            let mut inner = self.inner.lock();
            if inner.finished || !inner.ready {
                return Err(CommandError::Closed);
            }
            if inner.pending_opens >= MAX_PENDING_OPENS_PER_SESSION {
                return Err(CommandError::TooMany);
            }
            inner.pending_opens += 1;
        }
        let session = self.clone();
        runtime().spawn(async move {
            let opened = open(&session, bidirectional).await;
            session.inner.lock().pending_opens -= 1;
            match opened {
                Ok((send, recv)) => {
                    let Some(registered) = session.register(send.is_some(), recv.is_some()) else {
                        session.emit(Event::OpenFailed {
                            session: session.id,
                            request,
                            message: "too many open streams".into(),
                        });
                        if let Some(mut send) = send {
                            let _ = send.reset(VarInt::from_u32(0));
                        }
                        if let Some(recv) = recv {
                            recv.stop(VarInt::from_u32(0));
                        }
                        return;
                    };
                    if let Some(send) = &send {
                        send.set_priority(send_order);
                    }
                    session.emit(Event::Opened { session: session.id, request, stream: registered.id });
                    session.start_stream_tasks(registered, send, recv);
                }
                Err(message) => {
                    session.emit(Event::OpenFailed { session: session.id, request, message });
                }
            }
        });
        Ok(())
    }

    pub(crate) fn write(&self, stream: u32, request: u32, bytes: Vec<u8>) -> Result<(), CommandError> {
        self.send_op(stream, SendOp::Write { request, bytes })
    }

    pub(crate) fn finish(&self, stream: u32) -> Result<(), CommandError> {
        self.send_op(stream, SendOp::Finish)
    }

    pub(crate) fn reset_send(&self, stream: u32, code: u8) -> Result<(), CommandError> {
        self.send_op(stream, SendOp::Reset(code))
    }

    pub(crate) fn set_send_order(&self, stream: u32, order: i32) -> Result<(), CommandError> {
        self.send_op(stream, SendOp::Priority(order))
    }

    pub(crate) fn stop_receiving(&self, stream: u32, code: u8) -> Result<(), CommandError> {
        let mut inner = self.inner.lock();
        let handle = inner.streams.get_mut(&stream).ok_or(CommandError::UnknownStream)?;
        let stop = handle.stop.take().ok_or(CommandError::Closed)?;
        stop.send(code).map_err(|_| CommandError::Closed)
    }

    pub(crate) fn send_datagram(&self, bytes: &[u8]) -> Result<DatagramOutcome, CommandError> {
        let conn = self.connection().ok_or(CommandError::Closed)?;
        match conn.send_datagram(bytes) {
            Ok(()) => Ok(DatagramOutcome::Sent),
            Err(SendDatagramError::TooLarge | SendDatagramError::UnsupportedByPeer) => {
                Ok(DatagramOutcome::Dropped)
            }
            Err(SendDatagramError::NotConnected) => Err(CommandError::Closed),
        }
    }

    pub(crate) fn close(&self, code: u32, reason: &str) {
        let (conn, task) = {
            let mut inner = self.inner.lock();
            if inner.finished {
                return;
            }
            inner.local_close = Some((code, reason.to_owned()));
            (inner.conn.clone(), inner.task.clone())
        };
        match conn {
            // The owning task sees `LocallyClosed` and reports the close.
            Some(conn) => conn.close(VarInt::from_u32(code), reason.as_bytes()),
            None => {
                if let Some(task) = task {
                    task.abort();
                }
                self.finish_with(Event::Failed {
                    session: self.id,
                    message: "The session was closed before it was established.".into(),
                });
            }
        }
    }

    pub(crate) fn stats(&self) -> Stats {
        let mut stats = Stats {
            datagrams_dropped_incoming: self.dropped_incoming.load(Ordering::Relaxed),
            ..Stats::default()
        };
        let Some(conn) = self.connection() else { return stats };
        let quic = conn.quic_connection().stats();
        stats.bytes_sent = quic.udp_tx.bytes;
        stats.bytes_received = quic.udp_rx.bytes;
        stats.packets_sent = quic.path.sent_packets;
        stats.packets_received = quic.udp_rx.datagrams;
        stats.packets_lost = quic.path.lost_packets;
        stats.bytes_lost = quic.path.lost_bytes;
        let rtt = conn.rtt();
        let micros = u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX);
        let min = self.min_rtt_us.fetch_min(micros, Ordering::Relaxed).min(micros);
        let previous = self.last_rtt_us.swap(micros, Ordering::Relaxed);
        let variation = if previous == 0 {
            0
        } else {
            let deviation = micros.abs_diff(previous);
            let old = self.rtt_variation_us.load(Ordering::Relaxed);
            (old * 3 + deviation) / 4
        };
        self.rtt_variation_us.store(variation, Ordering::Relaxed);
        stats.smoothed_rtt_ms = micros as f64 / 1000.0;
        stats.min_rtt_ms = min as f64 / 1000.0;
        stats.rtt_variation_ms = variation as f64 / 1000.0;
        if micros > 0 {
            stats.estimated_send_rate =
                Some((quic.path.cwnd as f64 * 8.0 / (micros as f64 / 1_000_000.0)) as u64);
        }
        stats.max_datagram_size =
            u32::try_from(conn.max_datagram_size().unwrap_or(0)).unwrap_or(u32::MAX);
        stats
    }
}

async fn open(
    session: &Arc<Session>,
    bidirectional: bool,
) -> Result<(Option<SendStream>, Option<RecvStream>), String> {
    let conn = session.connection().ok_or_else(|| "the session is closed".to_owned())?;
    if bidirectional {
        let opening = conn.open_bi().await.map_err(|error| error.to_string())?;
        let (send, recv) = opening.await.map_err(|error| error.to_string())?;
        Ok((Some(send), Some(recv)))
    } else {
        let opening = conn.open_uni().await.map_err(|error| error.to_string())?;
        let send = opening.await.map_err(|error| error.to_string())?;
        Ok((Some(send), None))
    }
}

pub(crate) fn start(session: Arc<Session>, params: ConnectParams) {
    let task = runtime().spawn(run(session.clone(), params));
    session.inner.lock().task = Some(task.abort_handle());
}

/// QUIC transport settings: keep-alive, idle timeout and the congestion controller
/// the page asked for. Returns the controller actually used.
fn transport_config(choice: crate::CongestionControl) -> (wtransport::quinn::TransportConfig, crate::CongestionControl) {
    use wtransport::quinn::congestion::{BbrConfig, CubicConfig};
    let mut transport = wtransport::quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(KEEP_ALIVE));
    if let Ok(idle) = wtransport::quinn::IdleTimeout::try_from(IDLE_TIMEOUT) {
        transport.max_idle_timeout(Some(idle));
    }
    let used = match choice {
        crate::CongestionControl::LowLatency => {
            transport.congestion_controller_factory(Arc::new(BbrConfig::default()));
            crate::CongestionControl::LowLatency
        }
        crate::CongestionControl::Throughput => {
            transport.congestion_controller_factory(Arc::new(CubicConfig::default()));
            crate::CongestionControl::Throughput
        }
        crate::CongestionControl::Default => crate::CongestionControl::Default,
    };
    (transport, used)
}

struct Connected {
    endpoint: Box<dyn Any + Send>,
    connection: Connection,
    protocol: String,
    congestion: crate::CongestionControl,
}

async fn connect(params: &ConnectParams) -> Result<Connected, String> {
    let builder = ClientConfig::builder().with_bind_default();
    let builder = if params.server_certificate_hashes.is_empty() {
        builder.with_native_certs()
    } else {
        builder.with_server_certificate_hashes(
            params.server_certificate_hashes.iter().map(|hash| Sha256Digest::new(*hash)),
        )
    };
    let mut config = builder.build();
    let (transport, congestion) = transport_config(params.congestion_control);
    config.quic_config_mut().transport_config(Arc::new(transport));
    let endpoint = Endpoint::client(config).map_err(|error| error.to_string())?;

    let with_origin = params.origin != "null" && !params.origin.is_empty();
    let build = |include_origin: bool| {
        let mut builder = ConnectOptions::builder(params.url.as_str());
        if include_origin {
            builder = builder.add_header("origin", &params.origin);
        }
        if !params.protocols.is_empty() {
            builder = builder.add_header("wt-available-protocols", crate::available_protocols_header(&params.protocols));
        }
        builder.build()
    };
    let mut attempt = tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(build(with_origin))).await;
    if with_origin && matches!(attempt, Ok(Err(ConnectingError::ReservedHeader(_)))) {
        // Some stacks reserve the header; connect without it rather than fail.
        attempt = tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(build(false))).await;
    }
    match attempt {
        Ok(Ok(connection)) => {
            let header = connection
                .response_headers()
                .and_then(|headers| headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("wt-protocol")))
                .map(|(_, value)| value.as_str());
            let protocol = crate::selected_protocol(header, &params.protocols);
            Ok(Connected { endpoint: Box::new(endpoint), connection, protocol, congestion })
        }
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("the connection attempt timed out".to_owned()),
    }
}

async fn run(session: Arc<Session>, params: ConnectParams) {
    let Connected { endpoint, connection, protocol, congestion } = match connect(&params).await {
        Ok(connected) => connected,
        Err(message) => {
            session.finish_with(Event::Failed { session: session.id, message });
            return;
        }
    };
    let max_datagram = connection.max_datagram_size();
    if params.require_unreliable && max_datagram.is_none() {
        connection.close(VarInt::from_u32(0), b"unreliable transport required");
        session.finish_with(Event::Failed {
            session: session.id,
            message: "requireUnreliable was set but the server does not support datagrams".into(),
        });
        return;
    }
    {
        let mut inner = session.inner.lock();
        if inner.finished {
            drop(inner);
            connection.close(VarInt::from_u32(0), b"");
            return;
        }
        inner.conn = Some(connection.clone());
        inner.ready = true;
    }
    session.emit(Event::Ready {
        session: session.id,
        reliability: if max_datagram.is_some() {
            Reliability::SupportedWithUnreliable
        } else {
            Reliability::ReliableOnly
        },
        max_datagram_size: max_datagram.map_or(0, |size| u32::try_from(size).unwrap_or(u32::MAX)),
        protocol,
        congestion_control: congestion,
    });

    let draining = {
        let session = session.clone();
        let connection = connection.clone();
        runtime().spawn(async move {
            connection.draining().await;
            session.emit(Event::Draining { session: session.id });
        })
    };
    let loops = [
        runtime().spawn(accept_bidirectional(session.clone(), connection.clone())),
        runtime().spawn(accept_unidirectional(session.clone(), connection.clone())),
        runtime().spawn(receive_datagrams(session.clone(), connection.clone())),
        draining,
    ];
    let error = connection.closed().await;
    for task in &loops {
        task.abort();
    }
    let event = closed_event(&session, error);
    session.finish_with(event);
    drop(endpoint);
}

fn closed_event(session: &Session, error: ConnectionError) -> Event {
    let id = session.id;
    match error {
        ConnectionError::ApplicationClosed(close) => Event::Closed {
            session: id,
            code: u32::try_from(close.code().into_inner()).unwrap_or(u32::MAX),
            reason: String::from_utf8_lossy(close.reason()).into_owned(),
            clean: true,
        },
        ConnectionError::LocallyClosed => {
            let (code, reason) = session.inner.lock().local_close.clone().unwrap_or_default();
            Event::Closed { session: id, code, reason, clean: true }
        }
        other => Event::Closed { session: id, code: 0, reason: other.to_string(), clean: false },
    }
}

async fn accept_bidirectional(session: Arc<Session>, connection: Connection) {
    while let Ok((send, recv)) = connection.accept_bi().await {
        accept_incoming(&session, Some(send), Some(recv));
    }
}

async fn accept_unidirectional(session: Arc<Session>, connection: Connection) {
    while let Ok(recv) = connection.accept_uni().await {
        accept_incoming(&session, None, Some(recv));
    }
}

fn accept_incoming(session: &Arc<Session>, send: Option<SendStream>, recv: Option<RecvStream>) {
    let Some(registered) = session.register(send.is_some(), recv.is_some()) else {
        // Over the stream limit: refuse the stream instead of tracking it.
        if let Some(mut send) = send {
            let _ = send.reset(VarInt::from_u32(0));
        }
        if let Some(recv) = recv {
            recv.stop(VarInt::from_u32(0));
        }
        return;
    };
    session.emit(Event::Incoming {
        session: session.id,
        stream: registered.id,
        bidirectional: send.is_some() && recv.is_some(),
    });
    session.start_stream_tasks(registered, send, recv);
}

async fn receive_datagrams(session: Arc<Session>, connection: Connection) {
    while let Ok(datagram) = connection.receive_datagram().await {
        session.emit(Event::Datagram { session: session.id, bytes: datagram.payload().to_vec() });
    }
}

fn wire_code(code: u8) -> VarInt {
    VarInt::try_from_u64(codes::app_to_wire(code)).unwrap_or(VarInt::from_u32(0))
}

async fn send_task(
    session: Arc<Session>,
    stream: u32,
    mut send: SendStream,
    mut ops: mpsc::UnboundedReceiver<SendOp>,
) {
    enum Step {
        Op(Option<SendOp>),
        Stopped(StreamWriteError),
    }
    loop {
        let step = tokio::select! {
            op = ops.recv() => Step::Op(op),
            error = send.stopped() => Step::Stopped(error),
        };
        match step {
            Step::Op(None) => break,
            Step::Op(Some(SendOp::Write { request, bytes })) => match send.write_all(&bytes).await {
                Ok(()) => session.emit(Event::Written { session: session.id, stream, request }),
                Err(error) => {
                    session.emit(Event::WriteFailed {
                        session: session.id,
                        stream,
                        request,
                        message: error.to_string(),
                    });
                    if let StreamWriteError::Stopped(code) = error {
                        session.emit(Event::SendStopped {
                            session: session.id,
                            stream,
                            code: codes::wire_to_app(code.into_inner()),
                        });
                    }
                    break;
                }
            },
            Step::Op(Some(SendOp::Finish)) => {
                match send.finish().await {
                    Ok(()) => session.emit(Event::Finished { session: session.id, stream }),
                    Err(error) => session.emit(Event::WriteFailed {
                        session: session.id,
                        stream,
                        request: 0,
                        message: error.to_string(),
                    }),
                }
                break;
            }
            Step::Op(Some(SendOp::Reset(code))) => {
                let _ = send.reset(wire_code(code));
                break;
            }
            Step::Op(Some(SendOp::Priority(order))) => send.set_priority(order),
            Step::Stopped(error) => {
                let code = match error {
                    StreamWriteError::Stopped(code) => codes::wire_to_app(code.into_inner()),
                    _ => None,
                };
                session.emit(Event::SendStopped { session: session.id, stream, code });
                break;
            }
        }
    }
    session.end_send(stream);
}

async fn recv_task(
    session: Arc<Session>,
    stream: u32,
    mut recv: RecvStream,
    mut stop: oneshot::Receiver<u8>,
) {
    enum Step {
        Read(Result<Option<usize>, StreamReadError>),
        Stop(Result<u8, oneshot::error::RecvError>),
    }
    let mut buffer = vec![0_u8; READ_BUFFER];
    loop {
        // Stop reading while the page has not drained earlier data; QUIC flow
        // control then slows the peer.
        session.client.wait_for_space().await;
        let step = tokio::select! {
            read = recv.read(&mut buffer[..]) => Step::Read(read),
            requested = &mut stop => Step::Stop(requested),
        };
        match step {
            Step::Read(Ok(Some(length))) => session.emit(Event::Data {
                session: session.id,
                stream,
                bytes: buffer[..length].to_vec(),
            }),
            Step::Read(Ok(None)) => {
                session.emit(Event::Fin { session: session.id, stream });
                break;
            }
            Step::Read(Err(error)) => {
                let code = match error {
                    StreamReadError::Reset(code) => codes::wire_to_app(code.into_inner()),
                    _ => None,
                };
                session.emit(Event::RecvReset { session: session.id, stream, code });
                break;
            }
            Step::Stop(Ok(code)) => {
                recv.stop(wire_code(code));
                break;
            }
            // The handle was dropped: the session ended or the stream was forgotten.
            Step::Stop(Err(_)) => break,
        }
    }
    session.end_recv(stream);
}
