//! Aries WebRTC.
//!
//! A process-wide hub runs the `webrtc` crate (ICE with STUN/TURN, DTLS-SRTP,
//! SCTP data channels) on its own tokio runtime. The script engine talks to it
//! through [`call`], which carries JSON:
//!
//! * `call("pc.create", ...)`, `call("pc.createOffer", ...)` and so on run an
//!   operation. Short operations return a value at once. Operations that need
//!   the network return `{}` and later deliver a `done` event carrying the same
//!   `req` id.
//! * Events (state changes, ICE candidates, data channel messages, remote
//!   tracks, completions) are queued with `aries_capture::push_event`; the
//!   script thread drains them with `aries_capture::drain_events`.
//!
//! Media goes through `aries-capture` tracks. Local tracks are encoded (H.264,
//! VP8, VP9 or AV1 for video, whichever the peer negotiates and this build can
//! encode; Opus, PCMU or PCMA for audio) and sent. Remote tracks (H.264, VP8, VP9, AV1, Opus, PCMU, PCMA) are decoded
//! into new `aries-capture` tracks that `<video srcObject>` can paint.

mod av1;
mod codec;
mod ffmpeg_decode;
mod ffmpeg_encode;
#[cfg(feature = "h264")]
mod h264;
mod media;
mod video_send;

use aries_capture::{MediaKind, Track, lookup_track, register_remote_track};
use base64::Engine as _;
use bytes::Bytes;
use codec::VideoSendParameters;
use media::{MultiTrack, SenderControl};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MIME_TYPE_OPUS, MIME_TYPE_PCMA, MIME_TYPE_PCMU, MediaEngine};
use webrtc::api::{API, APIBuilder};
use webrtc::data_channel::RTCDataChannel;
use webrtc::data_channel::data_channel_init::RTCDataChannelInit;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::data_channel::data_channel_state::RTCDataChannelState;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::certificate::RTCCertificate;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::offer_answer_options::RTCOfferOptions;
use webrtc::peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::signaling_state::RTCSignalingState;
use webrtc::rtp_transceiver::rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType};
use webrtc::rtp_transceiver::rtp_sender::RTCRtpSender;
use webrtc::rtp_transceiver::rtp_transceiver_direction::RTCRtpTransceiverDirection;
use webrtc::rtp_transceiver::{RTCPFeedback, RTCRtpTransceiverInit};
use webrtc::track::track_local::TrackLocal;

/// DOMException-style failure of an operation.
#[derive(Debug, Clone)]
pub struct OpError {
    pub name: String,
    pub message: String,
}

impl OpError {
    fn new(name: &str, message: impl Into<String>) -> Self {
        Self { name: name.into(), message: message.into() }
    }
    fn invalid_state(message: impl Into<String>) -> Self {
        Self::new("InvalidStateError", message)
    }
    fn operation(message: impl Into<String>) -> Self {
        Self::new("OperationError", message)
    }
    fn type_error(message: impl Into<String>) -> Self {
        Self::new("TypeError", message)
    }
}

type OpResult = Result<Value, OpError>;

struct SenderEntry {
    sender: Arc<RTCRtpSender>,
    local: Arc<MultiTrack>,
    kind: MediaKind,
    control: Arc<SenderControl>,
}

struct Peer {
    pc: Arc<RTCPeerConnection>,
    senders: Mutex<HashMap<u64, SenderEntry>>,
    channels: Mutex<HashMap<u64, Arc<RTCDataChannel>>>,
    /// Capture tracks created for remote media; ended when the peer closes.
    remote_tracks: Mutex<Vec<Arc<Track>>>,
}

struct Hub {
    runtime: tokio::runtime::Runtime,
    api: API,
    next_id: AtomicU64,
    peers: Mutex<HashMap<u64, Arc<Peer>>>,
    certificates: Mutex<HashMap<u64, RTCCertificate>>,
}

static HUB: OnceLock<Hub> = OnceLock::new();

fn hub() -> &'static Hub {
    HUB.get_or_init(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("aries-webrtc")
            .enable_all()
            .build()
            .expect("aries-webrtc runtime");
        Hub {
            runtime,
            api: build_api().expect("aries-webrtc media engine"),
            next_id: AtomicU64::new(1),
            peers: Mutex::new(HashMap::new()),
            certificates: Mutex::new(HashMap::new()),
        }
    })
}

/// Runs one async WebRTC operation to completion from synchronous code.
///
/// Callers include the script-engine render runtime, which is itself inside a
/// tokio runtime; calling `block_on` there panics with "Cannot start a runtime
/// from within a runtime". The operation is driven on a short-lived thread
/// through the hub's handle instead, which keeps the hub's reactor and timers
/// and needs no `'static` borrows.
fn wait_on_hub<F>(future: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    let handle = hub().runtime.handle();
    std::thread::scope(|scope| {
        scope
            .spawn(move || handle.block_on(future))
            .join()
            .expect("aries-webrtc operation thread panicked")
    })
}

fn next_id() -> u64 {
    hub().next_id.fetch_add(1, Ordering::Relaxed)
}

/// Events go to the queue shared with capture (`aries_capture::drain_events`).
fn emit(event: Value) {
    aries_capture::push_event(event);
}

/// True while at least one peer connection is open.
pub fn is_active() -> bool {
    HUB.get().is_some_and(|hub| !hub.peers.lock().is_empty())
}

fn video_codec(mime: &str, payload_type: u8, fmtp: &str) -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
        capability: RTCRtpCodecCapability {
            mime_type: mime.to_owned(),
            clock_rate: 90_000,
            channels: 0,
            sdp_fmtp_line: fmtp.to_owned(),
            rtcp_feedback: vec![
                RTCPFeedback { typ: "nack".into(), parameter: String::new() },
                RTCPFeedback { typ: "nack".into(), parameter: "pli".into() },
            ],
        },
        payload_type,
        ..Default::default()
    }
}

fn audio_codec(mime: &str, payload_type: u8, clock_rate: u32, channels: u16, fmtp: &str) -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
        capability: RTCRtpCodecCapability {
            mime_type: mime.to_owned(),
            clock_rate,
            channels,
            sdp_fmtp_line: fmtp.to_owned(),
            rtcp_feedback: vec![],
        },
        payload_type,
        ..Default::default()
    }
}

/// Codecs offered: H.264 (feature `h264`), VP8, VP9 and AV1 (sending needs the
/// libvpx and libaom encoders in the FFmpeg build), Opus, PCMU and PCMA.
fn build_api() -> Result<API, webrtc::Error> {
    let mut engine = MediaEngine::default();
    #[cfg(feature = "h264")]
    {
        let h264 = "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=";
        for (payload_type, profile) in [(media::PT_H264[0], "42e01f"), (media::PT_H264[1], "42001f")] {
            engine.register_codec(
                video_codec(media::MIME_H264, payload_type, &format!("{h264}{profile}")),
                RTPCodecType::Video,
            )?;
        }
    }
    engine.register_codec(video_codec(media::MIME_VP8, media::PT_VP8, ""), RTPCodecType::Video)?;
    engine.register_codec(video_codec(media::MIME_VP9, media::PT_VP9, "profile-id=0"), RTPCodecType::Video)?;
    engine.register_codec(
        video_codec(media::MIME_AV1, media::PT_AV1, "level-idx=5;profile=0;tier=0"),
        RTPCodecType::Video,
    )?;
    engine.register_codec(
        audio_codec(MIME_TYPE_OPUS, codec::AudioCodec::Opus.payload_type(), 48_000, 2, "minptime=10;useinbandfec=1"),
        RTPCodecType::Audio,
    )?;
    engine.register_codec(
        audio_codec(MIME_TYPE_PCMU, codec::AudioCodec::Pcmu.payload_type(), 8_000, 0, ""),
        RTPCodecType::Audio,
    )?;
    engine.register_codec(
        audio_codec(MIME_TYPE_PCMA, codec::AudioCodec::Pcma.payload_type(), 8_000, 0, ""),
        RTPCodecType::Audio,
    )?;
    let mut registry = Registry::new();
    registry = register_default_interceptors(registry, &mut engine)?;
    Ok(APIBuilder::new().with_media_engine(engine).with_interceptor_registry(registry).build())
}

// ---------------------------------------------------------------- operations

/// Runs one operation. See the module docs for the contract.
pub fn call(op: &str, args: &Value) -> OpResult {
    match op {
        "pc.create" => pc_create(args),
        "pc.close" => pc_close(args),
        "pc.setConfiguration" => pc_set_configuration(args),
        "pc.restartIce" => {
            let peer = peer_arg(args)?;
            wait_on_hub(peer.pc.restart_ice()).map_err(op_err)?;
            Ok(Value::Null)
        }
        "pc.createOffer" => async_op(args, |peer, args| async move {
            let restart = args.get("iceRestart").and_then(Value::as_bool).unwrap_or(false);
            let options = restart.then(|| RTCOfferOptions { ice_restart: true, ..Default::default() });
            let offer = peer.pc.create_offer(options).await.map_err(op_err)?;
            Ok(description_json(&offer))
        }),
        "pc.createAnswer" => async_op(args, |peer, _| async move {
            let answer = peer.pc.create_answer(None).await.map_err(op_err)?;
            Ok(description_json(&answer))
        }),
        "pc.setLocalDescription" => async_op(args, |peer, args| async move {
            // Without a description the browser picks offer or answer from the signaling state.
            let description = match args.get("sdp").and_then(Value::as_str) {
                Some(sdp) if !sdp.is_empty() => parse_description(&args)?,
                _ if args.get("type").and_then(Value::as_str) == Some("rollback") => parse_description(&args)?,
                _ => match peer.pc.signaling_state() {
                    RTCSignalingState::HaveRemoteOffer | RTCSignalingState::HaveLocalPranswer => {
                        peer.pc.create_answer(None).await.map_err(op_err)?
                    }
                    _ => peer.pc.create_offer(None).await.map_err(op_err)?,
                },
            };
            peer.pc.set_local_description(description).await.map_err(op_err)?;
            Ok(Value::Null)
        }),
        "pc.setRemoteDescription" => async_op(args, |peer, args| async move {
            let description = parse_description(&args)?;
            peer.pc.set_remote_description(description).await.map_err(op_err)?;
            Ok(Value::Null)
        }),
        "pc.addIceCandidate" => async_op(args, |peer, args| async move {
            let candidate = args.get("candidate").and_then(Value::as_str).unwrap_or_default();
            if candidate.is_empty() {
                return Ok(Value::Null); // end-of-candidates marker
            }
            peer.pc
                .add_ice_candidate(RTCIceCandidateInit {
                    candidate: candidate.to_owned(),
                    sdp_mid: args.get("sdpMid").and_then(Value::as_str).map(str::to_owned),
                    sdp_mline_index: args.get("sdpMLineIndex").and_then(Value::as_u64).map(|v| v as u16),
                    username_fragment: args.get("usernameFragment").and_then(Value::as_str).map(str::to_owned),
                })
                .await
                .map_err(op_err)?;
            Ok(Value::Null)
        }),
        "pc.getStats" => async_op(args, |peer, _| async move {
            let report = peer.pc.get_stats().await;
            serde_json::to_value(&report.reports).map_err(|e| OpError::operation(e.to_string()))
        }),
        "pc.descriptions" => pc_descriptions(args),
        "pc.state" => pc_state(args),
        "pc.transports" => pc_transports(args),
        "pc.transceivers" => pc_transceivers(args),
        "pc.setDirection" => pc_set_direction(args),
        "pc.stopTransceiver" => pc_stop_transceiver(args),
        "pc.addTrack" => pc_add_track(args),
        "pc.removeTrack" => pc_remove_track(args),
        "pc.replaceTrack" => pc_replace_track(args),
        "pc.setSenderParameters" => pc_set_sender_parameters(args),
        "pc.addTransceiver" => pc_add_transceiver(args),
        "pc.createDataChannel" => pc_create_data_channel(args),
        "dc.send" => dc_send(args),
        "dc.close" => dc_close(args),
        "dc.bufferedAmount" => dc_buffered_amount(args),
        "dc.setLowThreshold" => dc_set_low_threshold(args),
        "cert.generate" => cert_generate(),
        "rtc.capabilities" => {
            let send: Vec<&str> = video_send::send_codecs().iter().map(|codec| codec.mime()).collect();
            let mut receive = vec![media::MIME_VP8, media::MIME_VP9, media::MIME_AV1];
            if cfg!(feature = "h264") {
                receive.insert(0, media::MIME_H264);
            }
            Ok(json!({ "sendVideo": send, "receiveVideo": receive }))
        }
        "track.clone" => {
            let track = track_arg(args, "trackId")?;
            Ok(json!({ "trackId": track.clone_track().id() }))
        }
        "track.stop" => {
            if let Some(track) = lookup_track(u64_arg(args, "trackId")?) {
                track.stop();
            }
            Ok(Value::Null)
        }
        "track.setEnabled" => {
            let track = track_arg(args, "trackId")?;
            track.set_enabled(args.get("enabled").and_then(Value::as_bool).unwrap_or(true));
            Ok(Value::Null)
        }
        "track.info" => {
            let track = track_arg(args, "trackId")?;
            let (width, height, frame_rate) = track.settings();
            Ok(json!({
                "kind": track.kind().as_str(), "label": track.label(),
                "deviceId": track.device_id(), "ended": track.is_ended(),
                "remote": track.is_remote(), "enabled": track.is_enabled(),
                "width": width, "height": height, "frameRate": frame_rate,
            }))
        }
        _ => Err(OpError::type_error(format!("unknown operation {op}"))),
    }
}

fn op_err(error: webrtc::Error) -> OpError {
    use webrtc::Error as E;
    match error {
        E::ErrConnectionClosed | E::ErrSignalingStateCannotRollback => OpError::invalid_state(error.to_string()),
        E::ErrSessionDescriptionNoFingerprint
        | E::ErrSessionDescriptionInvalidFingerprint
        | E::ErrSessionDescriptionMissingIceUfrag
        | E::ErrSessionDescriptionMissingIcePwd => OpError::new("InvalidAccessError", error.to_string()),
        other => OpError::operation(other.to_string()),
    }
}

fn u64_arg(args: &Value, key: &str) -> Result<u64, OpError> {
    args.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| OpError::type_error(format!("missing {key}")))
}

fn peer_arg(args: &Value) -> Result<Arc<Peer>, OpError> {
    let id = u64_arg(args, "id")?;
    hub()
        .peers
        .lock()
        .get(&id)
        .cloned()
        .ok_or_else(|| OpError::invalid_state("RTCPeerConnection is closed"))
}

fn track_arg(args: &Value, key: &str) -> Result<Arc<Track>, OpError> {
    lookup_track(u64_arg(args, key)?).ok_or_else(|| OpError::invalid_state("The track has ended"))
}

/// Queues the operation on the runtime; its outcome arrives as a `done` event.
fn async_op<F, Fut>(args: &Value, work: F) -> OpResult
where
    F: FnOnce(Arc<Peer>, Value) -> Fut + Send + 'static,
    Fut: Future<Output = OpResult> + Send + 'static,
{
    let req = u64_arg(args, "req")?;
    let peer = peer_arg(args)?;
    let args = args.clone();
    hub().runtime.spawn(async move {
        let result = work(peer, args).await;
        emit(match result {
            Ok(value) => json!({ "type": "done", "req": req, "ok": true, "value": value }),
            Err(error) => json!({
                "type": "done", "req": req, "ok": false,
                "error": { "name": error.name, "message": error.message },
            }),
        });
    });
    Ok(json!({}))
}

fn description_json(description: &RTCSessionDescription) -> Value {
    json!({ "type": description.sdp_type.to_string(), "sdp": description.sdp })
}

fn parse_description(args: &Value) -> Result<RTCSessionDescription, OpError> {
    let sdp = args.get("sdp").and_then(Value::as_str).unwrap_or_default().to_owned();
    let kind = args.get("type").and_then(Value::as_str).unwrap_or("offer");
    let result = match kind {
        "offer" => RTCSessionDescription::offer(sdp),
        "answer" => RTCSessionDescription::answer(sdp),
        "pranswer" => RTCSessionDescription::pranswer(sdp),
        // A rollback carries no SDP; the type is deserialized so the library sees its own rollback value.
        "rollback" => {
            return serde_json::from_value::<RTCSessionDescription>(json!({ "type": "rollback", "sdp": "" }))
                .map_err(|e| OpError::operation(e.to_string()));
        }
        other => return Err(OpError::type_error(format!("invalid SDP type {other}"))),
    };
    result.map_err(|e| OpError::new("InvalidAccessError", e.to_string()))
}

fn parse_configuration(args: &Value) -> Result<RTCConfiguration, OpError> {
    let mut configuration = RTCConfiguration::default();
    let config = args.get("config").unwrap_or(&Value::Null);
    if let Some(servers) = config.get("iceServers").and_then(Value::as_array) {
        for server in servers {
            let urls: Vec<String> = match server.get("urls") {
                Some(Value::String(url)) => vec![url.clone()],
                Some(Value::Array(list)) => list.iter().filter_map(|u| u.as_str().map(str::to_owned)).collect(),
                _ => return Err(OpError::new("SyntaxError", "iceServers entry needs urls")),
            };
            let needs_credentials = urls.iter().any(|u| u.starts_with("turn:") || u.starts_with("turns:"));
            let username = server.get("username").and_then(Value::as_str).unwrap_or_default();
            let credential = server.get("credential").and_then(Value::as_str).unwrap_or_default();
            if needs_credentials && (username.is_empty() || credential.is_empty()) {
                return Err(OpError::new("InvalidAccessError", "TURN servers need a username and credential"));
            }
            configuration.ice_servers.push(RTCIceServer {
                urls,
                username: username.to_owned(),
                credential: credential.to_owned(),
            });
        }
    }
    if config.get("iceTransportPolicy").and_then(Value::as_str) == Some("relay") {
        configuration.ice_transport_policy = RTCIceTransportPolicy::Relay;
    }
    if let Some(ids) = config.get("certificates").and_then(Value::as_array) {
        let stored = hub().certificates.lock();
        for id in ids.iter().filter_map(Value::as_u64) {
            let certificate = stored
                .get(&id)
                .ok_or_else(|| OpError::new("InvalidAccessError", "Unknown certificate"))?;
            configuration.certificates.push(certificate.clone());
        }
    }
    Ok(configuration)
}

fn pc_create(args: &Value) -> OpResult {
    let configuration = parse_configuration(args)?;
    let hub = hub();
    let pc = wait_on_hub(hub.api.new_peer_connection(configuration))
        .map_err(op_err)?;
    let id = next_id();
    let peer = Arc::new(Peer {
        pc: Arc::new(pc),
        senders: Mutex::new(HashMap::new()),
        channels: Mutex::new(HashMap::new()),
        remote_tracks: Mutex::new(Vec::new()),
    });
    wire_peer(id, &peer);
    hub.peers.lock().insert(id, peer);
    Ok(json!({ "id": id }))
}

fn pc_set_configuration(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let configuration = parse_configuration(args)?;
    wait_on_hub(peer.pc.set_configuration(configuration)).map_err(op_err)?;
    Ok(Value::Null)
}

fn pc_close(args: &Value) -> OpResult {
    let id = u64_arg(args, "id")?;
    let Some(peer) = hub().peers.lock().remove(&id) else {
        return Ok(Value::Null);
    };
    for entry in peer.senders.lock().drain().map(|(_, entry)| entry) {
        entry.control.stop.store(true, Ordering::Release);
    }
    // Remote tracks end with the connection. They are stopped first and silently:
    // close() fires no `ended` events (those are only for a remote end).
    for track in peer.remote_tracks.lock().drain(..) {
        track.stop();
    }
    let _ = wait_on_hub(peer.pc.close());
    Ok(Value::Null)
}

fn pc_state(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    Ok(json!({
        "signaling": peer.pc.signaling_state().to_string(),
        "iceGathering": peer.pc.ice_gathering_state().to_string(),
        "iceConnection": peer.pc.ice_connection_state().to_string(),
        "connection": peer.pc.connection_state().to_string(),
    }))
}

fn pc_descriptions(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let pick = |description: Option<RTCSessionDescription>| description.map_or(Value::Null, |d| description_json(&d));
    Ok(json!({
        "local": pick(wait_on_hub(peer.pc.local_description())),
        "currentLocal": pick(wait_on_hub(peer.pc.current_local_description())),
        "pendingLocal": pick(wait_on_hub(peer.pc.pending_local_description())),
        "remote": pick(wait_on_hub(peer.pc.remote_description())),
        "currentRemote": pick(wait_on_hub(peer.pc.current_remote_description())),
        "pendingRemote": pick(wait_on_hub(peer.pc.pending_remote_description())),
    }))
}

/// SCTP, DTLS and ICE transport state (`RTCSctpTransport`, `RTCDtlsTransport`, `RTCIceTransport`).
fn pc_transports(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let sctp = peer.pc.sctp();
    let dtls = peer.pc.dtls_transport();
    let remote_certificate = wait_on_hub(dtls.get_remote_certificate());
    Ok(json!({
        "sctp": {
            "state": sctp.state().to_string(),
            "maxMessageSize": sctp.get_capabilities().max_message_size,
            "maxChannels": sctp.max_channels(),
        },
        "dtls": {
            "state": dtls.state().to_string(),
            "remoteCertificate": base64::engine::general_purpose::STANDARD.encode(&remote_certificate),
        },
        "ice": {
            "state": dtls.ice_transport().state().to_string(),
            "gatheringState": peer.pc.ice_gathering_state().to_string(),
        },
    }))
}

// ----------------------------------------------------------------- certificates

/// `RTCPeerConnection.generateCertificate()`: an ECDSA P-256 certificate kept
/// in the hub and referenced by id from configurations.
/// Expiry in Unix milliseconds, read from the `EXPIRES` block that
/// `RTCCertificate::serialize_pem` writes (little-endian seconds).
fn certificate_expiry_ms(certificate: &RTCCertificate) -> u64 {
    use base64::Engine;
    let pem = certificate.serialize_pem();
    let mut lines = pem.lines();
    if lines.next() != Some("-----BEGIN EXPIRES-----") {
        return 0;
    }
    let body: String = lines.take_while(|line| !line.starts_with("-----END")).collect();
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(body.trim()) else {
        return 0;
    };
    let mut raw = [0u8; 8];
    let len = bytes.len().min(8);
    raw[..len].copy_from_slice(&bytes[..len]);
    u64::from_le_bytes(raw).saturating_mul(1000)
}

fn cert_generate() -> OpResult {
    let key_pair = rcgen::KeyPair::generate().map_err(|e| OpError::operation(e.to_string()))?;
    let certificate = RTCCertificate::from_key_pair(key_pair).map_err(op_err)?;
    let expires_ms = certificate_expiry_ms(&certificate);
    let fingerprints: Vec<Value> = certificate
        .get_fingerprints()
        .into_iter()
        .map(|f| json!({ "algorithm": f.algorithm, "value": f.value }))
        .collect();
    let id = next_id();
    hub().certificates.lock().insert(id, certificate);
    Ok(json!({ "certificate": id, "expires": expires_ms, "fingerprints": fingerprints }))
}

// ---------------------------------------------------------------- transceivers

fn direction_json(direction: RTCRtpTransceiverDirection) -> Value {
    match direction {
        RTCRtpTransceiverDirection::Unspecified => Value::Null,
        other => Value::String(other.to_string()),
    }
}

fn parse_direction(text: &str) -> Result<RTCRtpTransceiverDirection, OpError> {
    match text {
        "sendrecv" => Ok(RTCRtpTransceiverDirection::Sendrecv),
        "sendonly" => Ok(RTCRtpTransceiverDirection::Sendonly),
        "recvonly" => Ok(RTCRtpTransceiverDirection::Recvonly),
        "inactive" => Ok(RTCRtpTransceiverDirection::Inactive),
        other => Err(OpError::type_error(format!("invalid direction {other}"))),
    }
}

/// The peer's transceivers in creation order (the index is used by the other transceiver ops).
fn pc_transceivers(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let list = wait_on_hub(peer.pc.get_transceivers());
    Ok(Value::Array(
        list.iter()
            .map(|t| {
                json!({
                    "kind": t.kind().to_string(),
                    "mid": t.mid().map(|mid| mid.to_string()),
                    "direction": direction_json(t.direction()),
                    "currentDirection": direction_json(t.current_direction()),
                })
            })
            .collect(),
    ))
}

fn transceiver_at(peer: &Peer, args: &Value) -> Result<Arc<webrtc::rtp_transceiver::RTCRtpTransceiver>, OpError> {
    let index = u64_arg(args, "index")? as usize;
    wait_on_hub(peer.pc.get_transceivers())
        .get(index)
        .cloned()
        .ok_or_else(|| OpError::invalid_state("Unknown transceiver"))
}

fn pc_set_direction(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let direction = parse_direction(args.get("direction").and_then(Value::as_str).unwrap_or_default())?;
    let transceiver = transceiver_at(&peer, args)?;
    wait_on_hub(transceiver.set_direction(direction));
    Ok(Value::Null)
}

fn pc_stop_transceiver(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let transceiver = transceiver_at(&peer, args)?;
    wait_on_hub(transceiver.stop()).map_err(op_err)?;
    Ok(Value::Null)
}

fn pc_add_transceiver(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let kind = match args.get("kind").and_then(Value::as_str) {
        Some("audio") => RTPCodecType::Audio,
        Some("video") => RTPCodecType::Video,
        _ => return Err(OpError::type_error("kind must be audio or video")),
    };
    let direction = parse_direction(args.get("direction").and_then(Value::as_str).unwrap_or("sendrecv"))?;
    wait_on_hub(peer.pc.add_transceiver_from_kind(
        kind,
        Some(RTCRtpTransceiverInit { direction, send_encodings: vec![] }),
    ))
    .map_err(op_err)?;
    Ok(Value::Null)
}

// ------------------------------------------------------------------- events

fn wire_peer(id: u64, peer: &Arc<Peer>) {
    let pc = &peer.pc;
    pc.on_signaling_state_change(Box::new(move |state| {
        emit(json!({ "type": "signaling", "pc": id, "state": state.to_string() }));
        Box::pin(async {})
    }));
    pc.on_ice_gathering_state_change(Box::new(move |state| {
        emit(json!({ "type": "icegathering", "pc": id, "state": state.to_string() }));
        Box::pin(async {})
    }));
    pc.on_ice_connection_state_change(Box::new(move |state| {
        emit(json!({ "type": "iceconnection", "pc": id, "state": state.to_string() }));
        Box::pin(async {})
    }));
    pc.on_peer_connection_state_change(Box::new(move |state| {
        emit(json!({ "type": "connection", "pc": id, "state": state.to_string() }));
        Box::pin(async {})
    }));
    pc.on_negotiation_needed(Box::new(move || {
        emit(json!({ "type": "negotiationneeded", "pc": id }));
        Box::pin(async {})
    }));
    pc.on_ice_candidate(Box::new(move |candidate| {
        match candidate.and_then(|c| c.to_json().ok()) {
            Some(init) => emit(json!({
                "type": "icecandidate", "pc": id,
                "candidate": init.candidate, "sdpMid": init.sdp_mid,
                "sdpMLineIndex": init.sdp_mline_index,
                "usernameFragment": init.username_fragment,
            })),
            // None marks the end of gathering.
            None => emit(json!({ "type": "icecandidate", "pc": id, "candidate": Value::Null })),
        }
        Box::pin(async {})
    }));
    let weak_peer = Arc::downgrade(peer);
    pc.on_data_channel(Box::new(move |channel| {
        if let Some(peer) = weak_peer.upgrade() {
            let dc_id = next_id();
            peer.channels.lock().insert(dc_id, Arc::clone(&channel));
            emit(json!({ "type": "datachannel", "pc": id, "dc": dc_id, "info": channel_info(&channel) }));
            wire_channel(dc_id, &channel);
            if channel.ready_state() == RTCDataChannelState::Open {
                emit(json!({ "type": "dc-open", "dc": dc_id }));
            }
        }
        Box::pin(async {})
    }));
    let weak_peer = Arc::downgrade(peer);
    pc.on_track(Box::new(move |remote, _receiver, _transceiver| {
        if let Some(peer) = weak_peer.upgrade() {
            let kind = match remote.kind() {
                RTPCodecType::Video => MediaKind::Video,
                _ => MediaKind::Audio,
            };
            let capture_track = register_remote_track(kind, &format!("remote {}", kind.as_str()));
            peer.remote_tracks.lock().push(Arc::clone(&capture_track));
            emit(json!({
                "type": "track", "pc": id, "kind": kind.as_str(),
                "trackId": capture_track.id(), "remoteId": remote.id(),
                "streamId": remote.stream_id(),
            }));
            let pc = Arc::clone(&peer.pc);
            hub().runtime.spawn(async move {
                match kind {
                    MediaKind::Video => media::receive_video(pc, remote, capture_track).await,
                    MediaKind::Audio => media::receive_audio(remote, capture_track).await,
                }
            });
        }
        Box::pin(async {})
    }));
}

fn channel_info(channel: &Arc<RTCDataChannel>) -> Value {
    json!({
        "label": channel.label(), "ordered": channel.ordered(),
        "maxPacketLifeTime": channel.max_packet_lifetime(),
        "maxRetransmits": channel.max_retransmits(),
        "protocol": channel.protocol(), "negotiated": channel.negotiated(),
        "id": channel.id(),
    })
}

fn wire_channel(dc_id: u64, channel: &Arc<RTCDataChannel>) {
    channel.on_open(Box::new(move || {
        emit(json!({ "type": "dc-open", "dc": dc_id }));
        Box::pin(async {})
    }));
    channel.on_close(Box::new(move || {
        emit(json!({ "type": "dc-close", "dc": dc_id }));
        Box::pin(async {})
    }));
    channel.on_error(Box::new(move |error| {
        emit(json!({ "type": "dc-error", "dc": dc_id, "message": error.to_string() }));
        Box::pin(async {})
    }));
    channel.on_buffered_amount_low(Box::new(move || {
        emit(json!({ "type": "dc-bufferedlow", "dc": dc_id }));
        Box::pin(async {})
    }));
    channel.on_message(Box::new(move |message: DataChannelMessage| {
        if message.is_string {
            emit(json!({
                "type": "dc-message", "dc": dc_id,
                "text": String::from_utf8_lossy(&message.data),
            }));
        } else {
            emit(json!({
                "type": "dc-message", "dc": dc_id,
                "binary": base64::engine::general_purpose::STANDARD.encode(&message.data),
            }));
        }
        Box::pin(async {})
    }));
}

// ------------------------------------------------------------ data channels

fn pc_create_data_channel(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let label = args.get("label").and_then(Value::as_str).unwrap_or_default();
    let init = args.get("init").unwrap_or(&Value::Null);
    let options = RTCDataChannelInit {
        ordered: init.get("ordered").and_then(Value::as_bool),
        max_packet_life_time: init.get("maxPacketLifeTime").and_then(Value::as_u64).map(|v| v as u16),
        max_retransmits: init.get("maxRetransmits").and_then(Value::as_u64).map(|v| v as u16),
        protocol: init.get("protocol").and_then(Value::as_str).map(str::to_owned),
        negotiated: if init.get("negotiated").and_then(Value::as_bool) == Some(true) {
            init.get("id").and_then(Value::as_u64).map(|v| v as u16)
        } else {
            None
        },
    };
    let channel = wait_on_hub(peer.pc.create_data_channel(label, Some(options)))
        .map_err(op_err)?;
    let dc_id = next_id();
    peer.channels.lock().insert(dc_id, Arc::clone(&channel));
    wire_channel(dc_id, &channel);
    Ok(json!({ "dc": dc_id, "info": channel_info(&channel) }))
}

fn channel_arg(args: &Value) -> Result<Arc<RTCDataChannel>, OpError> {
    let dc_id = u64_arg(args, "dc")?;
    let peers = hub().peers.lock();
    for peer in peers.values() {
        if let Some(channel) = peer.channels.lock().get(&dc_id) {
            return Ok(Arc::clone(channel));
        }
    }
    Err(OpError::invalid_state("RTCDataChannel is not open"))
}

fn dc_send(args: &Value) -> OpResult {
    let channel = channel_arg(args)?;
    let text = args.get("text").and_then(Value::as_str).map(str::to_owned);
    let binary = match args.get("binary").and_then(Value::as_str) {
        Some(encoded) => Some(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|e| OpError::type_error(e.to_string()))?,
        ),
        None => None,
    };
    hub().runtime.spawn(async move {
        let _ = match (text, binary) {
            (Some(text), _) => channel.send_text(text).await.map(|_| ()),
            (None, Some(bytes)) => channel.send(&Bytes::from(bytes)).await.map(|_| ()),
            _ => Ok(()),
        };
    });
    Ok(Value::Null)
}

fn dc_close(args: &Value) -> OpResult {
    let channel = channel_arg(args)?;
    hub().runtime.spawn(async move {
        let _ = channel.close().await;
    });
    Ok(Value::Null)
}

fn dc_buffered_amount(args: &Value) -> OpResult {
    let channel = channel_arg(args)?;
    Ok(json!(wait_on_hub(channel.buffered_amount())))
}

fn dc_set_low_threshold(args: &Value) -> OpResult {
    let channel = channel_arg(args)?;
    let threshold = u64_arg(args, "threshold")? as usize;
    wait_on_hub(channel.set_buffered_amount_low_threshold(threshold));
    Ok(Value::Null)
}

// ------------------------------------------------------------------- tracks

fn pc_add_track(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let track = track_arg(args, "trackId")?;
    let stream_id = args.get("streamId").and_then(Value::as_str).unwrap_or("aries-stream");
    let local = MultiTrack::new(track.kind(), format!("aries-track-{}", track.id()), stream_id.to_owned());
    let track_local = Arc::clone(&local) as Arc<dyn TrackLocal + Send + Sync>;
    // `reuse` is the index of a receive-only transceiver of this kind that never sent: the
    // track goes on its sender instead of creating a second transceiver (a second m-line).
    let sender = match args.get("reuse").and_then(Value::as_u64) {
        Some(index) => {
            let transceiver = transceiver_at(&peer, &json!({ "index": index }))?;
            let wanted_kind = match track.kind() {
                MediaKind::Video => RTPCodecType::Video,
                MediaKind::Audio => RTPCodecType::Audio,
            };
            let sender = wait_on_hub(transceiver.sender());
            if transceiver.kind() != wanted_kind || wait_on_hub(sender.track()).is_some() {
                return Err(OpError::invalid_state("The transceiver cannot send this track"));
            }
            wait_on_hub(sender.replace_track(Some(track_local))).map_err(op_err)?;
            let direction = match transceiver.direction() {
                RTCRtpTransceiverDirection::Recvonly => RTCRtpTransceiverDirection::Sendrecv,
                RTCRtpTransceiverDirection::Inactive => RTCRtpTransceiverDirection::Sendonly,
                other => other,
            };
            wait_on_hub(transceiver.set_direction(direction));
            sender
        }
        None => wait_on_hub(peer.pc.add_track(track_local)).map_err(op_err)?,
    };
    let sender_id = next_id();
    let control = SenderControl::new();
    media::spawn_pump(&track, Arc::clone(&local), Arc::clone(&control), hub().runtime.handle().clone());
    // Incoming RTCP must be read for interceptors (NACK, receiver reports) and keyframe requests.
    hub().runtime.spawn(media::read_sender_rtcp(Arc::clone(&sender), Arc::clone(&control)));
    peer.senders.lock().insert(
        sender_id,
        SenderEntry { sender, local, kind: track.kind(), control },
    );
    Ok(json!({ "sender": sender_id }))
}

fn pc_remove_track(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let sender_id = u64_arg(args, "sender")?;
    let Some(entry) = peer.senders.lock().remove(&sender_id) else {
        return Ok(Value::Null);
    };
    entry.control.stop.store(true, Ordering::Release);
    wait_on_hub(peer.pc.remove_track(&entry.sender)).map_err(op_err)?;
    Ok(Value::Null)
}

/// Swaps the capture track behind an existing sender without renegotiation.
fn pc_replace_track(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let sender_id = u64_arg(args, "sender")?;
    let mut senders = peer.senders.lock();
    let entry = senders
        .get_mut(&sender_id)
        .ok_or_else(|| OpError::invalid_state("The sender was removed"))?;
    match args.get("trackId").and_then(Value::as_u64) {
        Some(track_id) => {
            let track = lookup_track(track_id).ok_or_else(|| OpError::invalid_state("The track has ended"))?;
            if track.kind() != entry.kind {
                return Err(OpError::type_error("Track kind does not match the sender"));
            }
            // Starting the new pump retires the old one through the generation counter.
            media::spawn_pump(&track, Arc::clone(&entry.local), Arc::clone(&entry.control), hub().runtime.handle().clone());
        }
        // replaceTrack(null): stop sending but keep the sender.
        None => {
            entry.control.generation.fetch_add(1, Ordering::AcqRel);
        }
    }
    Ok(Value::Null)
}

/// `RTCRtpSender.setParameters()`: `maxBitrate`, `maxFramerate`,
/// `scaleResolutionDownBy` and `active` of the first encoding take effect on
/// the next frame. Other fields (priority, ptime, DSCP) have no counterpart in
/// the encoder or the transport and are accepted without effect.
fn pc_set_sender_parameters(args: &Value) -> OpResult {
    let peer = peer_arg(args)?;
    let sender_id = u64_arg(args, "sender")?;
    let senders = peer.senders.lock();
    let entry = senders
        .get(&sender_id)
        .ok_or_else(|| OpError::invalid_state("The sender was removed"))?;
    let encoding = args.get("encoding").unwrap_or(&Value::Null);
    let mut parameters = VideoSendParameters::default();
    parameters.max_bitrate_bps = encoding.get("maxBitrate").and_then(Value::as_u64).map(|v| v as u32);
    parameters.max_framerate = encoding.get("maxFramerate").and_then(Value::as_f64).map(|v| v as f32);
    parameters.scale_down_by = encoding
        .get("scaleResolutionDownBy")
        .and_then(Value::as_f64)
        .map_or(1.0, |v| (v as f32).max(1.0));
    *entry.control.parameters.lock() = parameters;
    entry
        .control
        .active
        .store(encoding.get("active").and_then(Value::as_bool).unwrap_or(true), Ordering::Release);
    Ok(Value::Null)
}
