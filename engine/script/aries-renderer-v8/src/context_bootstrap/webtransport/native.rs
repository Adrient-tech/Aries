//! The single native function behind the WebTransport script: `native(op, client, ...args)`.
//!
//! Errors are thrown as `Name|message`; the script turns them into DOMExceptions.
//! Events are returned by `poll` as one ArrayBuffer (little endian):
//! `u32 count`, then per event `u8 kind, u32 session` and
//!
//! | kind | event        | fields |
//! |------|--------------|--------|
//! | 1    | Ready        | `u8 reliability (0 pending, 1 reliable-only, 2 supported-with-unreliable)`, `u32 maxDatagramSize`, `blob protocol`, `u8 congestionControl (0 default, 1 throughput, 2 low-latency)` |
//! | 2    | Failed       | `blob message` |
//! | 3    | Closed       | `u32 code`, `blob reason`, `u8 clean` |
//! | 4    | Incoming     | `u32 stream`, `u8 bidirectional` |
//! | 5    | Opened       | `u32 request`, `u32 stream` |
//! | 6    | OpenFailed   | `u32 request`, `blob message` |
//! | 7    | Data         | `u32 stream`, `blob bytes` |
//! | 8    | Fin          | `u32 stream` |
//! | 9    | RecvReset    | `u32 stream`, `i32 code (-1 = none)` |
//! | 10   | SendStopped  | `u32 stream`, `i32 code (-1 = none)` |
//! | 11   | Written      | `u32 stream`, `u32 request` |
//! | 12   | WriteFailed  | `u32 stream`, `u32 request`, `blob message` |
//! | 13   | Finished     | `u32 stream` |
//! | 14   | Datagram     | `blob bytes` |
//! | 15   | Draining     | (none) |
//!
//! A `blob` is `u32 length` followed by the bytes.

use aries_webtransport as wt;

enum Reply {
    Undefined,
    Bool(bool),
    Number(f64),
    Bytes(Vec<u8>),
}

#[derive(Default)]
struct Pack(Vec<u8>);

impl Pack {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }
    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    fn i32(&mut self, value: i32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }
    fn blob(&mut self, bytes: &[u8]) {
        self.u32(u32::try_from(bytes.len()).unwrap_or(u32::MAX));
        self.0.extend_from_slice(bytes);
    }
}

fn pack_events(events: &[wt::Event]) -> Vec<u8> {
    let mut pack = Pack::default();
    pack.u32(events.len() as u32);
    for event in events {
        match event {
            wt::Event::Ready { session, reliability, max_datagram_size, protocol, congestion_control } => {
                pack.u8(1);
                pack.u32(*session);
                pack.u8(match reliability {
                    wt::Reliability::Pending => 0,
                    wt::Reliability::ReliableOnly => 1,
                    wt::Reliability::SupportedWithUnreliable => 2,
                });
                pack.u32(*max_datagram_size);
                pack.blob(protocol.as_bytes());
                pack.u8(match congestion_control {
                    wt::CongestionControl::Default => 0,
                    wt::CongestionControl::Throughput => 1,
                    wt::CongestionControl::LowLatency => 2,
                });
            }
            wt::Event::Draining { session } => {
                pack.u8(15);
                pack.u32(*session);
            }
            wt::Event::Failed { session, message } => {
                pack.u8(2);
                pack.u32(*session);
                pack.blob(message.as_bytes());
            }
            wt::Event::Closed { session, code, reason, clean } => {
                pack.u8(3);
                pack.u32(*session);
                pack.u32(*code);
                pack.blob(reason.as_bytes());
                pack.u8(u8::from(*clean));
            }
            wt::Event::Incoming { session, stream, bidirectional } => {
                pack.u8(4);
                pack.u32(*session);
                pack.u32(*stream);
                pack.u8(u8::from(*bidirectional));
            }
            wt::Event::Opened { session, request, stream } => {
                pack.u8(5);
                pack.u32(*session);
                pack.u32(*request);
                pack.u32(*stream);
            }
            wt::Event::OpenFailed { session, request, message } => {
                pack.u8(6);
                pack.u32(*session);
                pack.u32(*request);
                pack.blob(message.as_bytes());
            }
            wt::Event::Data { session, stream, bytes } => {
                pack.u8(7);
                pack.u32(*session);
                pack.u32(*stream);
                pack.blob(bytes);
            }
            wt::Event::Fin { session, stream } => {
                pack.u8(8);
                pack.u32(*session);
                pack.u32(*stream);
            }
            wt::Event::RecvReset { session, stream, code } => {
                pack.u8(9);
                pack.u32(*session);
                pack.u32(*stream);
                pack.i32(code.map_or(-1, i32::from));
            }
            wt::Event::SendStopped { session, stream, code } => {
                pack.u8(10);
                pack.u32(*session);
                pack.u32(*stream);
                pack.i32(code.map_or(-1, i32::from));
            }
            wt::Event::Written { session, stream, request } => {
                pack.u8(11);
                pack.u32(*session);
                pack.u32(*stream);
                pack.u32(*request);
            }
            wt::Event::WriteFailed { session, stream, request, message } => {
                pack.u8(12);
                pack.u32(*session);
                pack.u32(*stream);
                pack.u32(*request);
                pack.blob(message.as_bytes());
            }
            wt::Event::Finished { session, stream } => {
                pack.u8(13);
                pack.u32(*session);
                pack.u32(*stream);
            }
            wt::Event::Datagram { session, bytes } => {
                pack.u8(14);
                pack.u32(*session);
                pack.blob(bytes);
            }
        }
    }
    pack.0
}

fn command_error(error: wt::CommandError) -> String {
    match error {
        wt::CommandError::UnknownClient | wt::CommandError::UnknownSession => {
            "InvalidStateError|The WebTransport session is closed.".to_owned()
        }
        wt::CommandError::UnknownStream | wt::CommandError::Closed => {
            "InvalidStateError|The stream is closed.".to_owned()
        }
        wt::CommandError::TooLarge => "RangeError|The chunk is too large.".to_owned(),
        wt::CommandError::TooMany => {
            "QuotaExceededError|Too many streams are being opened.".to_owned()
        }
    }
}

fn connect_error(error: &wt::ConnectError) -> String {
    match error {
        wt::ConnectError::InvalidUrl(message) => format!("SyntaxError|{message}"),
        wt::ConnectError::Unsupported => format!("NotSupportedError|{error}"),
        wt::ConnectError::UnknownClient => format!("InvalidStateError|{error}"),
        wt::ConnectError::TooManySessions => format!("QuotaExceededError|{error}"),
        wt::ConnectError::InvalidParameters(message) => format!("TypeError|{message}"),
        wt::ConnectError::ProxyConfigured => format!("NetworkError|{error}"),
    }
}

struct Args<'a, 's, 'i> {
    scope: &'a mut v8::PinScope<'s, 'i>,
    args: &'a v8::FunctionCallbackArguments<'s>,
}

impl Args<'_, '_, '_> {
    fn text(&mut self, index: i32) -> String {
        self.args.get(index).to_rust_string_lossy(self.scope)
    }
    fn number(&mut self, index: i32) -> f64 {
        self.args.get(index).number_value(self.scope).unwrap_or(0.0)
    }
    fn uint(&mut self, index: i32) -> u32 {
        let value = self.number(index);
        if value.is_finite() && value >= 0.0 { value.min(f64::from(u32::MAX)) as u32 } else { 0 }
    }
    fn int(&mut self, index: i32) -> i32 {
        let value = self.number(index);
        if value.is_finite() {
            value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
        } else {
            0
        }
    }
    fn flag(&mut self, index: i32) -> bool {
        self.args.get(index).boolean_value(self.scope)
    }
    fn bytes(&mut self, index: i32) -> Result<Vec<u8>, String> {
        aries_v8_util::buffer_source_bytes_from_value(self.scope, self.args.get(index))
            .ok_or_else(|| "TypeError|expected a buffer".to_owned())
    }
}

/// Document URL, serialized origin and secure-context flag of the realm
/// calling `connect`, after the connect-src policy allowed `url`.
struct Realm {
    origin: String,
}

/// Checks the realm and the connect policy for `url`.
fn check_realm(scope: &mut v8::PinScope<'_, '_>, url: &url::Url) -> Result<Realm, String> {
    if url.port().is_some_and(aries_fetch::is_bad_port) {
        return Err("SecurityError|The port is blocked.".to_owned());
    }
    let blocked = |url: &url::Url| {
        format!("SecurityError|Refused to connect to '{url}' because it violates the Content Security Policy connect-src directive.")
    };
    if let Some(host_ptr) = crate::util::context_host_ptr_from_global_bridge(scope) {
        let host = unsafe { &mut *host_ptr };
        let binding = host
            .current_runtime_window_execution_context_binding(scope)
            .ok_or("InvalidStateError|The owning document is no longer active.")?;
        let owner = binding.dispatch_scope();
        let document_url = match owner {
            crate::native_bridge::OwnerDispatchScope::Child(handle) => host
                .child_browsing_context_current_url(handle)
                .ok_or("InvalidStateError|The owning frame is gone.")?,
            crate::native_bridge::OwnerDispatchScope::LightweightPopup(popup_id) => host
                .lightweight_popup_document_url(popup_id)
                .ok_or("InvalidStateError|The owning popup is gone.")?,
            crate::native_bridge::OwnerDispatchScope::Top => host.document_url().clone(),
        };
        if !host.window_is_secure_context(scope, owner).unwrap_or(false) {
            return Err("SecurityError|WebTransport requires a secure context.".to_owned());
        }
        let origin = host
            .window_document_origin(owner)
            .map(|origin| origin.to_string())
            .unwrap_or_else(|| "null".to_owned());
        let outcome = host.check_document_connect_csp_for_owner(scope, owner, &document_url, url);
        if outcome.blocks_request() {
            return Err(blocked(url));
        }
        return Ok(Realm { origin });
    }
    // A worker has no window host.
    let document_url = crate::worker::worker_current_script_url(scope)
        .ok_or("InvalidStateError|The runtime is unavailable.")?;
    match crate::worker::check_worker_websocket_csp(scope, &document_url, url) {
        Some(outcome) if !outcome.blocks_request() => {}
        Some(_) => return Err(blocked(url)),
        None => return Err("InvalidStateError|The runtime is unavailable.".to_owned()),
    }
    Ok(Realm { origin: document_url.origin().ascii_serialization() })
}

fn run<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Result<Reply, String> {
    let mut a = Args { scope, args };
    let op = a.text(0);
    let client = a.number(1).max(0.0) as u64;
    match op.as_str() {
        "supported" => Ok(Reply::Bool(wt::supported())),
        "client" => Ok(Reply::Number(wt::open_client() as f64)),
        "closeClient" => {
            wt::close_client(client);
            Ok(Reply::Undefined)
        }
        // (op, client, url, hashes(32*n bytes), requireUnreliable, congestionControl 0/1/2, protocols JSON array)
        "connect" => {
            let input = a.text(2);
            let hashes = a.bytes(3)?;
            let require_unreliable = a.flag(4);
            let congestion = match a.uint(5) {
                1 => wt::CongestionControl::Throughput,
                2 => wt::CongestionControl::LowLatency,
                _ => wt::CongestionControl::Default,
            };
            let protocols: Vec<String> = if a.args.get(6).is_null_or_undefined() {
                Vec::new()
            } else {
                serde_json::from_str(&a.text(6)).map_err(|_| "TypeError|protocols must be a list of strings".to_owned())?
            };
            let url = wt::validate_url(&input).map_err(|error| connect_error(&error))?;
            let realm = check_realm(a.scope, &url)?;
            let server_certificate_hashes: Vec<[u8; 32]> = hashes
                .chunks_exact(32)
                .map(|chunk| {
                    let mut digest = [0_u8; 32];
                    digest.copy_from_slice(chunk);
                    digest
                })
                .collect();
            let params = wt::ConnectParams {
                url,
                origin: realm.origin,
                server_certificate_hashes,
                require_unreliable,
                congestion_control: congestion,
                protocols,
            };
            wt::connect(client, params)
                .map(|session| Reply::Number(f64::from(session)))
                .map_err(|error| connect_error(&error))
        }
        // (op, client, max) -> packed events
        "poll" => {
            let max = a.uint(2).clamp(1, 512) as usize;
            Ok(Reply::Bytes(pack_events(&wt::drain_events(client, max))))
        }
        // (op, client, session, bidirectional, request, sendOrder)
        "open" => {
            let (session, bidirectional, request, order) =
                (a.uint(2), a.flag(3), a.uint(4), a.int(5));
            wt::open_stream(client, session, bidirectional, request, order)
                .map(|()| Reply::Undefined)
                .map_err(command_error)
        }
        // (op, client, session, stream, request, bytes)
        "write" => {
            let (session, stream, request) = (a.uint(2), a.uint(3), a.uint(4));
            let bytes = a.bytes(5)?;
            wt::write(client, session, stream, request, bytes)
                .map(|()| Reply::Undefined)
                .map_err(command_error)
        }
        "finish" => {
            let (session, stream) = (a.uint(2), a.uint(3));
            wt::finish(client, session, stream).map(|()| Reply::Undefined).map_err(command_error)
        }
        // (op, client, session, stream, code)
        "reset" => {
            let (session, stream, code) = (a.uint(2), a.uint(3), a.uint(4).min(255) as u8);
            wt::reset_send(client, session, stream, code)
                .map(|()| Reply::Undefined)
                .map_err(command_error)
        }
        "stop" => {
            let (session, stream, code) = (a.uint(2), a.uint(3), a.uint(4).min(255) as u8);
            wt::stop_receiving(client, session, stream, code)
                .map(|()| Reply::Undefined)
                .map_err(command_error)
        }
        // (op, client, session, stream, sendOrder)
        "order" => {
            let (session, stream, order) = (a.uint(2), a.uint(3), a.int(4));
            wt::set_send_order(client, session, stream, order)
                .map(|()| Reply::Undefined)
                .map_err(command_error)
        }
        // (op, client, session, bytes) -> 0 sent, 1 dropped
        "datagram" => {
            let session = a.uint(2);
            let bytes = a.bytes(3)?;
            wt::send_datagram(client, session, &bytes)
                .map(|outcome| Reply::Number(if outcome == wt::DatagramOutcome::Sent { 0.0 } else { 1.0 }))
                .map_err(command_error)
        }
        // (op, client, session, code, reason)
        "closeSession" => {
            let (session, code) = (a.uint(2), a.uint(3));
            let reason = a.text(4);
            wt::close_session(client, session, code, &reason)
                .map(|()| Reply::Undefined)
                .map_err(command_error)
        }
        // (op, client, session) -> 14 f64 values
        "stats" => {
            let session = a.uint(2);
            let stats = wt::stats(client, session).map_err(command_error)?;
            let mut bytes = Vec::with_capacity(14 * 8);
            for value in [
                stats.bytes_sent as f64,
                stats.bytes_received as f64,
                stats.packets_sent as f64,
                stats.packets_received as f64,
                stats.packets_lost as f64,
                stats.bytes_lost as f64,
                stats.smoothed_rtt_ms,
                stats.min_rtt_ms,
                stats.rtt_variation_ms,
                stats.estimated_send_rate.map_or(-1.0, |rate| rate as f64),
                stats.datagrams_dropped_incoming as f64,
                stats.datagrams_expired_outgoing as f64,
                stats.datagrams_lost_outgoing as f64,
                f64::from(stats.max_datagram_size),
            ] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            Ok(Reply::Bytes(bytes))
        }
        other => Err(format!("TypeError|unknown WebTransport operation {other}")),
    }
}

pub(super) fn call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    match run(&mut *scope, &args) {
        Ok(Reply::Undefined) => rv.set_undefined(),
        Ok(Reply::Bool(value)) => rv.set_bool(value),
        Ok(Reply::Number(value)) => rv.set_double(value),
        Ok(Reply::Bytes(bytes)) => {
            if let Some(buffer) = aries_v8_util::array_buffer_from_bytes(scope, bytes) {
                rv.set(buffer.into());
            }
        }
        Err(message) => aries_v8_util::throw_error(scope, &message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_events_match_the_documented_layout() {
        let packed = pack_events(&[
            wt::Event::Data { session: 7, stream: 2, bytes: vec![1, 2, 3] },
            wt::Event::RecvReset { session: 7, stream: 2, code: None },
        ]);
        let mut expected = Vec::new();
        expected.extend_from_slice(&2_u32.to_le_bytes());
        expected.push(7);
        expected.extend_from_slice(&7_u32.to_le_bytes());
        expected.extend_from_slice(&2_u32.to_le_bytes());
        expected.extend_from_slice(&3_u32.to_le_bytes());
        expected.extend_from_slice(&[1, 2, 3]);
        expected.push(9);
        expected.extend_from_slice(&7_u32.to_le_bytes());
        expected.extend_from_slice(&2_u32.to_le_bytes());
        expected.extend_from_slice(&(-1_i32).to_le_bytes());
        assert_eq!(packed, expected);
    }
}
