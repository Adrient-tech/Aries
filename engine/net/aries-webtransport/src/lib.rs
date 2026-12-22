//! WebTransport client for pages: sessions over HTTP/3 and QUIC.
//!
//! The crate knows nothing about JavaScript. A page realm opens a *client*
//! (`open_client`), starts sessions on it (`connect`), sends commands
//! (`open_stream`, `write`, `finish`, `send_datagram`, `close_session`, ...)
//! and collects what happened with `drain_events`. Network work runs on a small
//! dedicated tokio runtime; `drain_events` never blocks.
//!
//! Safe limits (all constants below):
//! * sessions per client and per process, streams per session, pending stream
//!   openings per session;
//! * at most `MAX_QUEUED_EVENT_BYTES` of undelivered received data per client.
//!   When a page does not drain, the reading tasks stop reading, so QUIC flow
//!   control slows the peer instead of memory growing;
//! * at most `MAX_QUEUED_DATAGRAMS` undelivered datagrams per client (oldest dropped);
//! * only `https` URLs without credentials or fragment, a 1 KiB close reason,
//!   at most 16 pinned certificate hashes.
//! * a connection is refused when an HTTP proxy is configured for the host:
//!   QUIC cannot be tunnelled through it, and sending UDP around the proxy would
//!   leak the client address the user asked to hide.
//!
//! Hook (renderer): `aries-renderer-v8/src/context_bootstrap/webtransport`.

mod codes;
#[cfg(feature = "quic")]
mod quic;
#[cfg(not(feature = "quic"))]
#[path = "quic_stub.rs"]
mod quic;

pub use codes::{app_to_wire, wire_to_app};

use parking_lot::Mutex;
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
};

pub const MAX_SESSIONS_PER_CLIENT: usize = 32;
pub const MAX_SESSIONS_PER_PROCESS: usize = 256;
pub const MAX_STREAMS_PER_SESSION: usize = 1024;
pub const MAX_PENDING_OPENS_PER_SESSION: usize = 128;
pub const MAX_QUEUED_EVENT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_QUEUED_DATAGRAMS: usize = 1024;
pub const MAX_WRITE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_CLOSE_REASON_BYTES: usize = 1024;
pub const MAX_CERTIFICATE_HASHES: usize = 16;

/// `congestionControl` hint: `Throughput` uses CUBIC, `LowLatency` uses BBR,
/// `Default` the stack's default (CUBIC).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CongestionControl {
    #[default]
    Default,
    Throughput,
    LowLatency,
}

#[derive(Clone, Debug)]
pub struct ConnectParams {
    /// Already parsed; `connect` re-validates it.
    pub url: url::Url,
    /// Serialized origin of the page, sent as the `Origin` request header.
    pub origin: String,
    /// SHA-256 digests of acceptable leaf certificates (`serverCertificateHashes`).
    pub server_certificate_hashes: Vec<[u8; 32]>,
    pub require_unreliable: bool,
    pub congestion_control: CongestionControl,
    /// Application protocols offered in `WT-Available-Protocols` (already validated).
    pub protocols: Vec<String>,
}

/// Checks one `protocols` entry: 1..=512 bytes of visible ASCII without `"` or `\`.
pub fn valid_protocol(protocol: &str) -> bool {
    (1..=512).contains(&protocol.len())
        && protocol.bytes().all(|byte| (0x20..0x7f).contains(&byte) && byte != b'"' && byte != b'\\')
}

/// The `WT-Available-Protocols` value: a structured-field list of strings.
pub fn available_protocols_header(protocols: &[String]) -> String {
    protocols.iter().map(|protocol| format!("\"{protocol}\"")).collect::<Vec<_>>().join(", ")
}

/// The protocol the server selected in `WT-Protocol`, if it is one of `offered`.
pub fn selected_protocol(header: Option<&str>, offered: &[String]) -> String {
    let Some(value) = header.map(str::trim) else { return String::new() };
    let value = value.split(';').next().unwrap_or_default().trim();
    let value = value.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(value);
    if offered.iter().any(|protocol| protocol == value) { value.to_owned() } else { String::new() }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reliability {
    Pending,
    ReliableOnly,
    SupportedWithUnreliable,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Ready {
        session: u32,
        reliability: Reliability,
        max_datagram_size: u32,
        /// Selected application protocol, empty when none.
        protocol: String,
        congestion_control: CongestionControl,
    },
    /// The server asked to finish (GOAWAY or DRAIN_WEBTRANSPORT_SESSION).
    Draining { session: u32 },
    Failed { session: u32, message: String },
    Closed { session: u32, code: u32, reason: String, clean: bool },
    Incoming { session: u32, stream: u32, bidirectional: bool },
    Opened { session: u32, request: u32, stream: u32 },
    OpenFailed { session: u32, request: u32, message: String },
    Data { session: u32, stream: u32, bytes: Vec<u8> },
    Fin { session: u32, stream: u32 },
    /// The peer reset the stream. `code` is `None` when it is not a WebTransport code.
    RecvReset { session: u32, stream: u32, code: Option<u8> },
    /// The peer asked us to stop sending (STOP_SENDING) or the stream failed.
    SendStopped { session: u32, stream: u32, code: Option<u8> },
    Written { session: u32, stream: u32, request: u32 },
    WriteFailed { session: u32, stream: u32, request: u32, message: String },
    /// `finish` completed: all data was handed to the peer.
    Finished { session: u32, stream: u32 },
    Datagram { session: u32, bytes: Vec<u8> },
}

impl Event {
    /// Bytes that count against `MAX_QUEUED_EVENT_BYTES`.
    fn weight(&self) -> usize {
        match self {
            Self::Data { bytes, .. } | Self::Datagram { bytes, .. } => bytes.len() + 32,
            _ => 32,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub packets_lost: u64,
    pub bytes_lost: u64,
    pub smoothed_rtt_ms: f64,
    pub min_rtt_ms: f64,
    pub rtt_variation_ms: f64,
    /// Bits per second, derived from the congestion window and RTT.
    pub estimated_send_rate: Option<u64>,
    pub datagrams_dropped_incoming: u64,
    pub datagrams_expired_outgoing: u64,
    pub datagrams_lost_outgoing: u64,
    pub max_datagram_size: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectError {
    /// Built without the `quic` feature or disabled with `ARIES_DISABLE_WEBTRANSPORT`.
    Unsupported,
    UnknownClient,
    TooManySessions,
    InvalidUrl(String),
    InvalidParameters(String),
    /// A proxy is configured for this host; QUIC cannot go through it.
    ProxyConfigured,
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("WebTransport is not available in this build"),
            Self::UnknownClient => f.write_str("the WebTransport client is closed"),
            Self::TooManySessions => f.write_str("too many open WebTransport sessions"),
            Self::InvalidUrl(message) | Self::InvalidParameters(message) => f.write_str(message),
            Self::ProxyConfigured => f.write_str(
                "WebTransport cannot be tunnelled through the configured proxy",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandError {
    UnknownClient,
    UnknownSession,
    UnknownStream,
    Closed,
    TooLarge,
    TooMany,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DatagramOutcome {
    Sent,
    /// Larger than the current maximum datagram size, or the peer has no datagram support.
    Dropped,
}

// ------------------------------------------------------------------ validation

/// Checks a WebTransport URL the way the specification requires: `https`,
/// a host, no credentials, no fragment. Bad-port blocking is the caller's job
/// (it shares the fetch policy list).
pub fn validate_url(input: &str) -> Result<url::Url, ConnectError> {
    let url = url::Url::parse(input).map_err(|error| ConnectError::InvalidUrl(error.to_string()))?;
    if url.scheme() != "https" {
        return Err(ConnectError::InvalidUrl("the URL scheme must be https".into()));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(ConnectError::InvalidUrl("the URL has no host".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConnectError::InvalidUrl("the URL must not contain credentials".into()));
    }
    if url.fragment().is_some() {
        return Err(ConnectError::InvalidUrl("the URL must not contain a fragment".into()));
    }
    Ok(url)
}

/// True when `env` names a proxy that applies to `host` (and `NO_PROXY` does not exempt it).
pub fn proxy_applies(host: &str, env: impl Fn(&str) -> Option<String>) -> bool {
    let configured = ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|name| env(name).is_some_and(|value| !value.trim().is_empty()));
    if !configured {
        return false;
    }
    let exempt = ["NO_PROXY", "no_proxy"]
        .iter()
        .filter_map(|name| env(name))
        .any(|list| {
            list.split(',').map(str::trim).filter(|entry| !entry.is_empty()).any(|entry| {
                let entry = entry.trim_start_matches('.');
                entry == "*" || host == entry || host.ends_with(&format!(".{entry}"))
            })
        });
    !exempt
}

// ------------------------------------------------------------------ registry

pub(crate) struct Client {
    events: Mutex<VecDeque<Event>>,
    queued_bytes: AtomicUsize,
    queued_datagrams: AtomicUsize,
    space: tokio::sync::Notify,
    sessions: Mutex<HashMap<u32, Arc<quic::Session>>>,
}

impl Client {
    fn new() -> Self {
        Self {
            events: Mutex::new(VecDeque::new()),
            queued_bytes: AtomicUsize::new(0),
            queued_datagrams: AtomicUsize::new(0),
            space: tokio::sync::Notify::new(),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn push(&self, event: Event) {
        let weight = event.weight();
        let is_datagram = matches!(event, Event::Datagram { .. });
        let mut events = self.events.lock();
        if is_datagram {
            if self.queued_datagrams.load(Ordering::Acquire) >= MAX_QUEUED_DATAGRAMS {
                // Drop the oldest undelivered datagram: stale datagrams are the least useful.
                if let Some(position) =
                    events.iter().position(|queued| matches!(queued, Event::Datagram { .. }))
                    && let Some(dropped) = events.remove(position)
                {
                    self.queued_bytes.fetch_sub(dropped.weight(), Ordering::AcqRel);
                    self.queued_datagrams.fetch_sub(1, Ordering::AcqRel);
                }
            }
            self.queued_datagrams.fetch_add(1, Ordering::AcqRel);
        }
        self.queued_bytes.fetch_add(weight, Ordering::AcqRel);
        events.push_back(event);
    }

    /// Completes when the undelivered backlog is below the limit.
    pub(crate) async fn wait_for_space(&self) {
        loop {
            if self.queued_bytes.load(Ordering::Acquire) <= MAX_QUEUED_EVENT_BYTES {
                return;
            }
            let notified = self.space.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.queued_bytes.load(Ordering::Acquire) <= MAX_QUEUED_EVENT_BYTES {
                return;
            }
            notified.await;
        }
    }

    fn drain(&self, max: usize) -> Vec<Event> {
        let mut events = self.events.lock();
        let take = max.min(events.len());
        let drained: Vec<Event> = events.drain(..take).collect();
        drop(events);
        let mut freed = 0;
        let mut datagrams = 0;
        for event in &drained {
            freed += event.weight();
            datagrams += usize::from(matches!(event, Event::Datagram { .. }));
        }
        self.queued_bytes.fetch_sub(freed, Ordering::AcqRel);
        self.queued_datagrams.fetch_sub(datagrams, Ordering::AcqRel);
        self.space.notify_waiters();
        drained
    }

    /// True when the next datagram would push out the oldest queued one.
    pub(crate) fn datagram_backlog_full(&self) -> bool {
        self.queued_datagrams.load(Ordering::Acquire) >= MAX_QUEUED_DATAGRAMS
    }

    pub(crate) fn remove_session(&self, id: u32) {
        self.sessions.lock().remove(&id);
    }
}

static CLIENTS: LazyLock<Mutex<HashMap<u64, Arc<Client>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_CLIENT: AtomicU64 = AtomicU64::new(1);
static NEXT_SESSION: AtomicU32 = AtomicU32::new(1);
pub(crate) static OPEN_SESSIONS: AtomicUsize = AtomicUsize::new(0);

fn client(id: u64) -> Option<Arc<Client>> {
    CLIENTS.lock().get(&id).cloned()
}

fn session_of(client_id: u64, session: u32) -> Result<Arc<quic::Session>, CommandError> {
    let client = client(client_id).ok_or(CommandError::UnknownClient)?;
    client.sessions.lock().get(&session).cloned().ok_or(CommandError::UnknownSession)
}

/// Whether sessions can be started at all.
pub fn supported() -> bool {
    quic::AVAILABLE && std::env::var_os("ARIES_DISABLE_WEBTRANSPORT").is_none()
}

/// A new event queue and session table for one page realm.
pub fn open_client() -> u64 {
    let id = NEXT_CLIENT.fetch_add(1, Ordering::Relaxed);
    CLIENTS.lock().insert(id, Arc::new(Client::new()));
    id
}

/// Closes every session of the client and forgets its queue.
pub fn close_client(id: u64) {
    let Some(client) = CLIENTS.lock().remove(&id) else { return };
    let sessions: Vec<Arc<quic::Session>> = client.sessions.lock().drain().map(|(_, s)| s).collect();
    for session in sessions {
        session.close(0, "");
    }
}

/// Starts a session; the outcome arrives as `Event::Ready` or `Event::Failed`.
pub fn connect(client_id: u64, params: ConnectParams) -> Result<u32, ConnectError> {
    if !supported() {
        return Err(ConnectError::Unsupported);
    }
    let client = client(client_id).ok_or(ConnectError::UnknownClient)?;
    let url = validate_url(params.url.as_str())?;
    if params.protocols.len() > 64 || !params.protocols.iter().all(|protocol| valid_protocol(protocol)) {
        return Err(ConnectError::InvalidParameters("invalid protocols".into()));
    }
    if params.server_certificate_hashes.len() > MAX_CERTIFICATE_HASHES {
        return Err(ConnectError::InvalidParameters("too many serverCertificateHashes".into()));
    }
    if let Some(host) = url.host_str()
        && proxy_applies(host, |name| std::env::var(name).ok())
    {
        return Err(ConnectError::ProxyConfigured);
    }
    if OPEN_SESSIONS.fetch_add(1, Ordering::AcqRel) >= MAX_SESSIONS_PER_PROCESS {
        OPEN_SESSIONS.fetch_sub(1, Ordering::AcqRel);
        return Err(ConnectError::TooManySessions);
    }
    let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    let session = Arc::new(quic::Session::new(id, client.clone()));
    {
        let mut sessions = client.sessions.lock();
        if sessions.len() >= MAX_SESSIONS_PER_CLIENT {
            OPEN_SESSIONS.fetch_sub(1, Ordering::AcqRel);
            return Err(ConnectError::TooManySessions);
        }
        sessions.insert(id, session.clone());
    }
    quic::start(session, ConnectParams { url, ..params });
    Ok(id)
}

/// Opens a locally initiated stream. `Event::Opened` or `Event::OpenFailed` follows.
pub fn open_stream(
    client_id: u64,
    session: u32,
    bidirectional: bool,
    request: u32,
    send_order: i32,
) -> Result<(), CommandError> {
    session_of(client_id, session)?.open_stream(bidirectional, request, send_order)
}

/// Queues `bytes` on a stream. `Event::Written` (or `WriteFailed`) follows once
/// the transport accepted them, which is what a script's write promise waits for.
pub fn write(
    client_id: u64,
    session: u32,
    stream: u32,
    request: u32,
    bytes: Vec<u8>,
) -> Result<(), CommandError> {
    if bytes.len() > MAX_WRITE_BYTES {
        return Err(CommandError::TooLarge);
    }
    session_of(client_id, session)?.write(stream, request, bytes)
}

/// Half-closes the send side after queued writes. `Event::Finished` follows.
pub fn finish(client_id: u64, session: u32, stream: u32) -> Result<(), CommandError> {
    session_of(client_id, session)?.finish(stream)
}

/// Aborts the send side with a stream error code (script `abort(reason)`).
pub fn reset_send(client_id: u64, session: u32, stream: u32, code: u8) -> Result<(), CommandError> {
    session_of(client_id, session)?.reset_send(stream, code)
}

/// Asks the peer to stop sending (script `cancel(reason)`).
pub fn stop_receiving(
    client_id: u64,
    session: u32,
    stream: u32,
    code: u8,
) -> Result<(), CommandError> {
    session_of(client_id, session)?.stop_receiving(stream, code)
}

pub fn set_send_order(
    client_id: u64,
    session: u32,
    stream: u32,
    order: i32,
) -> Result<(), CommandError> {
    session_of(client_id, session)?.set_send_order(stream, order)
}

pub fn send_datagram(
    client_id: u64,
    session: u32,
    bytes: &[u8],
) -> Result<DatagramOutcome, CommandError> {
    session_of(client_id, session)?.send_datagram(bytes)
}

/// Closes the session with an application code and reason (at most 1 KiB, cut at a character boundary).
pub fn close_session(
    client_id: u64,
    session: u32,
    code: u32,
    reason: &str,
) -> Result<(), CommandError> {
    let mut end = reason.len().min(MAX_CLOSE_REASON_BYTES);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    session_of(client_id, session)?.close(code, &reason[..end]);
    Ok(())
}

pub fn stats(client_id: u64, session: u32) -> Result<Stats, CommandError> {
    Ok(session_of(client_id, session)?.stats())
}

/// Takes up to `max` queued events, oldest first.
pub fn drain_events(client_id: u64, max: usize) -> Vec<Event> {
    client(client_id).map_or_else(Vec::new, |client| client.drain(max.max(1)))
}

/// Number of undelivered events for the client; lets a pump decide whether to poll again soon.
pub fn pending_events(client_id: u64) -> usize {
    client(client_id).map_or(0, |client| client.events.lock().len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_must_be_https_without_credentials_or_fragment() {
        assert!(validate_url("https://example.test:4433/wt").is_ok());
        for bad in [
            "http://example.test/",
            "wss://example.test/",
            "https://user:pw@example.test/",
            "https://example.test/#frag",
            "not a url",
        ] {
            assert!(validate_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn protocols_are_offered_and_selected() {
        let offered = vec!["chat".to_owned(), "v2".to_owned()];
        assert_eq!(available_protocols_header(&offered), "\"chat\", \"v2\"");
        assert_eq!(selected_protocol(Some("\"v2\""), &offered), "v2");
        assert_eq!(selected_protocol(Some("\"other\""), &offered), "");
        assert_eq!(selected_protocol(None, &offered), "");
        assert!(valid_protocol("a b") && !valid_protocol("") && !valid_protocol("x\"y"));
    }

    #[test]
    fn proxy_detection_honours_no_proxy() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(key, _)| *key == name).map(|(_, v)| (*v).to_owned())
        };
        assert!(!proxy_applies("a.test", env(&[])));
        assert!(proxy_applies("a.test", env(&[("HTTPS_PROXY", "http://proxy:3128")])));
        assert!(!proxy_applies(
            "a.example.test",
            env(&[("ALL_PROXY", "socks5://p:1080"), ("NO_PROXY", "localhost, .example.test")])
        ));
        assert!(!proxy_applies("anything.test", env(&[("https_proxy", "http://p"), ("no_proxy", "*")])));
        assert!(!proxy_applies("a.test", env(&[("HTTPS_PROXY", "  ")])));
    }

    #[test]
    fn events_drain_in_order_and_release_the_backlog() {
        let client = Client::new();
        client.push(Event::Data { session: 1, stream: 1, bytes: vec![0; 100] });
        client.push(Event::Fin { session: 1, stream: 1 });
        assert_eq!(client.queued_bytes.load(Ordering::Acquire), 132 + 32);
        let drained = client.drain(1);
        assert!(matches!(drained[0], Event::Data { .. }));
        assert_eq!(client.queued_bytes.load(Ordering::Acquire), 32);
        assert!(matches!(client.drain(10)[0], Event::Fin { .. }));
        assert_eq!(client.queued_bytes.load(Ordering::Acquire), 0);
    }

    #[test]
    fn the_oldest_datagram_is_dropped_when_the_backlog_is_full() {
        let client = Client::new();
        for index in 0..=MAX_QUEUED_DATAGRAMS {
            client.push(Event::Datagram { session: 1, bytes: vec![(index % 251) as u8] });
        }
        assert_eq!(client.events.lock().len(), MAX_QUEUED_DATAGRAMS);
        let first = client.drain(1);
        assert_eq!(first, vec![Event::Datagram { session: 1, bytes: vec![1] }]);
    }

    #[test]
    fn unknown_clients_and_sessions_are_rejected() {
        assert_eq!(finish(u64::MAX, 1, 1), Err(CommandError::UnknownClient));
        let client = open_client();
        assert_eq!(finish(client, 99, 1), Err(CommandError::UnknownSession));
        assert!(drain_events(client, 8).is_empty());
        close_client(client);
        assert_eq!(finish(client, 1, 1), Err(CommandError::UnknownClient));
    }

    #[test]
    fn close_reason_is_cut_on_a_character_boundary() {
        let client = open_client();
        // No session exists, but the cut must not panic on multi-byte text.
        let reason = "é".repeat(MAX_CLOSE_REASON_BYTES);
        assert_eq!(close_session(client, 1, 0, &reason), Err(CommandError::UnknownSession));
        close_client(client);
    }
}
