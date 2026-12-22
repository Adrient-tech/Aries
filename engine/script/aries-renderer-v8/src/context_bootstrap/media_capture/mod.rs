//! Native bridge between page scripts and `aries-capture` / `aries-webrtc`.
//!
//! This module is a child of `media_streams` (see the `#[path]` line there) so
//! it can build real `MediaStreamTrack` / `MediaStream` objects with the
//! private constructors in that file. It exposes one small object to a private
//! JavaScript layer (`media_capture.js`, `../webrtc/rtc.js`):
//!
//! * `call(op, json) -> json`: run an operation; `{"ok": value}` or `{"error": {name, message}}`.
//! * `poll(max) -> json`: drain queued events as a JSON array.
//! * `makeTrack(id)`, `makeStream(tracks)`, `trackId(track)`, `adoptTrack(track, id)`,
//!   `setElementTrack(mediaElement, id)` (see [`ELEMENT_TRACK_SLOT`]),
//!   `tickElement(mediaElement)` (repaint on new stream frames) and
//!   `setTrackMuted(track, bool)`.
//!
//! The JavaScript layer implements `navigator.mediaDevices.getUserMedia /
//! getDisplayMedia / enumerateDevices`, `RTCPeerConnection`, `RTCDataChannel`,
//! `RTCRtpSender/Receiver/Transceiver` on top of this bridge. Capture runs on
//! worker threads, so nothing here blocks the script thread except the short
//! operations documented in `aries-webrtc`.

use super::{KIND, LABEL, MUTED, new_stream, new_track, target, track_source};
use crate::util::{get_private_value, set_private_value, v8_string, v8str};
use anyhow::{Context as _, Result};
use serde_json::{Value, json};

/// Private slot holding the native `aries-capture` track id on a MediaStreamTrack.
const CAPTURE_TRACK_ID: &str = "__ariesCaptureTrackId";
/// Private key under which the bridge is stored on the global, so the JS layer
/// is installed once per window realm.
const BRIDGE_INSTALLED: &str = "__ariesRtcCaptureInstalled";
/// HOOK for the `<video>` / `<audio>` paint and playback path: when script sets
/// `element.srcObject`, this private slot on the element wrapper holds the
/// `aries-capture` track id to draw (0 or absent: no stream). Read it with
/// `get_private_value(scope, element, ELEMENT_TRACK_SLOT)`, then call
/// `aries_capture::lookup_track(id)` and `Track::latest_video_frame()`.
pub(crate) const ELEMENT_TRACK_SLOT: &str = "__ariesMediaElementTrackId";
const MAX_EVENTS_PER_POLL: usize = 256;

const MEDIA_CAPTURE_JS: &str = include_str!("media_capture.js");

/// Installs `navigator.mediaDevices` capture and WebRTC into the current window realm.
///
/// Call once per Window realm after the realm's interfaces exist (next to
/// `install_webdriver_script_factory` in `script_vm/post_parse.rs`, but after
/// the realm registration). Not for workers.
pub(crate) fn install_rtc_capture(
    scope: &mut v8::PinScope<'_, '_>,
) -> Result<()> {
    let global = scope.get_current_context().global(scope);
    if get_private_value(scope, global, BRIDGE_INSTALLED).is_some() {
        return Ok(());
    }
    let bridge = build_bridge(scope).context("failed to build the capture bridge")?;
    for source in [MEDIA_CAPTURE_JS, super::webrtc::RTC_JS] {
        let script = aries_v8_init::code_cache::compile_bootstrap(scope, "media-capture-shim", source)
            .context("failed to compile the capture shim")?;
        let function = crate::script_execution::execute_compiled_script(scope, script)
            .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
            .context("the capture shim did not evaluate to a function")?;
        let receiver = v8::undefined(scope);
        crate::script_execution::call_function(
            scope,
            function,
            receiver.into(),
            &[bridge.into(), global.into()],
        )
        .context("the capture shim threw while installing")?;
    }
    set_private_value(scope, global, BRIDGE_INSTALLED, v8::Boolean::new(scope, true).into());
    Ok(())
}

fn build_bridge<'s>(scope: &mut v8::PinScope<'s, '_>) -> Result<v8::Local<'s, v8::Object>> {
    let bridge = v8::Object::new(scope);
    let null = v8::null(scope);
    bridge.set_prototype(scope, null.into());
    macro_rules! add {
        ($name:literal, $callback:expr) => {{
            let function = v8::Function::new(scope, $callback).context("bridge function")?;
            let key = v8str(scope, $name);
            bridge.set(scope, key.into(), function.into());
        }};
    }
    add!("call", bridge_call);
    add!("poll", bridge_poll);
    add!("setWakeHandler", bridge_set_wake_handler);
    add!("makeTrack", bridge_make_track);
    add!("makeStream", bridge_make_stream);
    add!("trackId", bridge_track_id);
    add!("adoptTrack", bridge_adopt_track);
    add!("setElementTrack", bridge_set_element_track);
    add!("setTrackMuted", bridge_set_track_muted);
    add!("tickElement", bridge_tick_element);
    add!("brandNative", bridge_brand_native);
    Ok(bridge)
}

/// Interfaces the WebRTC shim may brand its objects as, so native APIs that
/// take them (`RTCDataChannelEvent`, `RTCTrackEvent` init members, stats
/// lookups) accept the shim's instances exactly like native ones.
const SHIM_BRANDABLE_INTERFACES: &[&str] = &[
    "RTCDataChannel",
    "RTCIceTransport",
    "RTCDtlsTransport",
    "RTCSctpTransport",
    "RTCRtpSender",
    "RTCRtpReceiver",
    "RTCRtpTransceiver",
    "RTCCertificate",
    "RTCStatsReport",
];

/// `bridge.brandNative(object, interfaceName)`: give a shim-made object the
/// native identity of one interface from [`SHIM_BRANDABLE_INTERFACES`].
fn bridge_brand_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Ok(object) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let name = args.get(1).to_rust_string_lossy(scope);
    let Some(interface) = SHIM_BRANDABLE_INTERFACES
        .iter()
        .copied()
        .find(|known| *known == name)
    else {
        rv.set_bool(false);
        return;
    };
    rv.set_bool(crate::web_api_interfaces::initialize(scope, object, interface).is_ok());
}

fn json_string<'s>(scope: &mut v8::PinScope<'s, '_>, value: &Value) -> v8::Local<'s, v8::String> {
    let text = value.to_string();
    v8_string(scope, &text).unwrap_or_else(|| v8str(scope, "null"))
}

/// `call(op, json) -> json`.
fn bridge_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let op = args.get(0).to_rust_string_lossy(scope);
    let payload = args.get(1).to_rust_string_lossy(scope);
    let arguments: Value = serde_json::from_str(&payload).unwrap_or(Value::Null);
    let outcome = if let Some(capture_op) = op.strip_prefix("capture.") {
        run_capture_op(capture_op, &arguments)
    } else {
        aries_webrtc::call(&op, &arguments).map_err(|error| (error.name, error.message))
    };
    let reply = match outcome {
        Ok(value) => json!({ "ok": value }),
        Err((name, message)) => json!({ "error": { "name": name, "message": message } }),
    };
    rv.set(json_string(scope, &reply).into());
}

/// `setWakeHandler(pump) -> boolean`: capture threads wake this Window's
/// event loop (a page task through its page waker) and `pump` drains the
/// events. False when the page has no task route; the script keeps polling.
fn bridge_set_wake_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Ok(pump) = v8::Local::<v8::Function>::try_from(args.get(0)) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let installed = crate::util::context_host_ptr_from_global_bridge(scope)
        // The host outlives the callbacks of its realm.
        .is_some_and(|host| unsafe { &mut *host }.set_capture_wake_handler(scope, pump));
    rv.set(v8::Boolean::new(scope, installed).into());
}

/// `poll(max) -> json array`.
fn bridge_poll<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let requested = args.get(0).uint32_value(scope).unwrap_or(64) as usize;
    let events = aries_capture::drain_events(requested.clamp(1, MAX_EVENTS_PER_POLL));
    rv.set(json_string(scope, &Value::Array(events)).into());
}

/// `makeTrack(id, muted) -> MediaStreamTrack` backed by the capture track `id`.
/// Remote tracks start muted and are unmuted when their first media arrives.
fn bridge_make_track<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let id = args.get(0).integer_value(scope).unwrap_or(0).max(0) as u64;
    let Some(capture) = aries_capture::lookup_track(id) else {
        rv.set_null();
        return;
    };
    let source = v8::Object::new(scope);
    let kind = match capture.kind() {
        aries_capture::MediaKind::Audio => "audio",
        aries_capture::MediaKind::Video => "video",
    };
    set_private_value(scope, source, KIND, v8str(scope, kind).into());
    let label = v8_string(scope, capture.label()).unwrap_or_else(|| v8str(scope, ""));
    set_private_value(scope, source, LABEL, label.into());
    let muted = args.get(1).boolean_value(scope);
    set_private_value(scope, source, MUTED, v8::Boolean::new(scope, muted).into());
    let live = v8str(scope, "live");
    let Some(track) = new_track(scope, source, true, live.into()) else {
        rv.set_null();
        return;
    };
    set_private_value(scope, track, CAPTURE_TRACK_ID, v8::Number::new(scope, id as f64).into());
    rv.set(track.into());
}

/// `makeStream(arrayOfTracks) -> MediaStream`.
fn bridge_make_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let mut tracks = Vec::new();
    if let Ok(array) = v8::Local::<v8::Array>::try_from(args.get(0)) {
        for index in 0..array.length() {
            if let Some(value) = array.get_index(scope, index)
                && let Ok(object) = v8::Local::<v8::Object>::try_from(value)
            {
                tracks.push(object);
            }
        }
    }
    match new_stream(scope, tracks) {
        Some(stream) => rv.set(stream.into()),
        None => rv.set_null(),
    }
}

fn capture_id_of<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> Option<u64> {
    let object = v8::Local::<v8::Object>::try_from(value).ok()?;
    let object = target(scope, object);
    let id = get_private_value(scope, object, CAPTURE_TRACK_ID)?;
    id.number_value(scope).map(|n| n as u64).filter(|n| *n != 0)
}

/// `trackId(track) -> number` (0 when the track is not capture-backed).
fn bridge_track_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let id = capture_id_of(scope, args.get(0)).unwrap_or(0);
    rv.set(v8::Number::new(scope, id as f64).into());
}

/// `adoptTrack(track, id)`: marks an existing native track (a clone) as backed by `id`.
fn bridge_adopt_track<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Ok(track) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let track = target(scope, track);
    let id = args.get(1).number_value(scope).unwrap_or(0.0);
    set_private_value(scope, track, CAPTURE_TRACK_ID, v8::Number::new(scope, id).into());
}

/// `setTrackMuted(track, muted)`: updates `MediaStreamTrack.muted`. The caller fires `mute` / `unmute`.
fn bridge_set_track_muted<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Ok(track) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let muted = args.get(1).boolean_value(scope);
    let source = track_source(scope, track);
    set_private_value(scope, source, MUTED, v8::Boolean::new(scope, muted).into());
}

/// `setElementTrack(element, id)`: records which capture track an element's `srcObject` draws.
fn bridge_set_element_track<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Ok(element) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let id = args.get(1).number_value(scope).unwrap_or(0.0);
    set_private_value(scope, element, ELEMENT_TRACK_SLOT, v8::Number::new(scope, id).into());
    // Tell the host which capture track the element paints (see video_playback.rs).
    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    {
        if let Ok((host_ptr, handle)) =
            crate::native_bridge::node_runtime_and_handle_from_object_or_detached(scope, element)
        {
            // SAFETY: the pointer comes from the element's own context host, which outlives this call.
            let host = unsafe { &mut *host_ptr };
            host.set_element_stream_track(handle, (id >= 1.0).then_some(id as u64));
        }
    }
}

/// `tickElement(element) -> bool`: repaints the element when its stream has a new
/// frame. Returns false once the element no longer shows a stream.
fn bridge_tick_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    #[allow(unused_mut)]
    let mut active = false;
    #[cfg(all(
        feature = "media-ext",
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    {
        if let Ok(element) = v8::Local::<v8::Object>::try_from(args.get(0))
            && let Ok((host_ptr, handle)) =
                crate::native_bridge::node_runtime_and_handle_from_object_or_detached(scope, element)
        {
            // SAFETY: as in `bridge_set_element_track`.
            active = unsafe { &mut *host_ptr }.tick_element_stream(handle);
        }
    }
    rv.set(v8::Boolean::new(scope, active).into());
}

type OpOutcome = Result<Value, (String, String)>;

fn run_capture_op(op: &str, args: &Value) -> OpOutcome {
    match op {
        "enumerateDevices" => {
            let with_labels = args.get("withLabels").and_then(Value::as_bool).unwrap_or(false);
            let devices: Vec<Value> = aries_capture::enumerate_devices(with_labels)
                .into_iter()
                .map(|device| {
                    json!({
                        "kind": device.kind.as_str(), "deviceId": device.device_id,
                        "groupId": device.group_id, "label": device.label,
                    })
                })
                .collect();
            Ok(Value::Array(devices))
        }
        "getUserMedia" => {
            let req = args.get("req").and_then(Value::as_u64).unwrap_or(0);
            let request = parse_user_media(args);
            spawn_capture("aries-get-user-media", req, move || aries_capture::get_user_media(&request));
            Ok(json!({}))
        }
        "getDisplayMedia" => {
            let req = args.get("req").and_then(Value::as_u64).unwrap_or(0);
            let request = aries_capture::DisplayMediaRequest {
                origin: args.get("origin").and_then(Value::as_str).unwrap_or_default().to_owned(),
                video: args.get("video").and_then(Value::as_bool).unwrap_or(true),
                audio: args.get("audio").and_then(Value::as_bool).unwrap_or(false),
            };
            spawn_capture("aries-get-display-media", req, move || aries_capture::get_display_media(&request));
            Ok(json!({}))
        }
        "applyConstraints" => {
            let req = args.get("req").and_then(Value::as_u64).unwrap_or(0);
            let track = args
                .get("trackId")
                .and_then(Value::as_u64)
                .and_then(aries_capture::lookup_track)
                .ok_or_else(|| ("InvalidStateError".to_owned(), "The track has ended".to_owned()))?;
            let constraints = parse_video_constraints(args.get("video").unwrap_or(&Value::Null));
            let spawned = std::thread::Builder::new()
                .name("aries-apply-constraints".into())
                .spawn(move || {
                    let event = match track.apply_video_constraints(&constraints) {
                        Ok(()) => json!({ "type": "done", "req": req, "ok": true, "value": null }),
                        Err(error) => json!({
                            "type": "done", "req": req, "ok": false,
                            "error": { "name": error.dom_name(), "message": error.message() },
                        }),
                    };
                    aries_capture::push_event(event);
                });
            if spawned.is_err() {
                return Err(("AbortError".into(), "Could not start the capture worker".into()));
            }
            Ok(json!({}))
        }
        "playAudio" => {
            let track = args
                .get("trackId")
                .and_then(Value::as_u64)
                .and_then(aries_capture::lookup_track)
                .ok_or_else(|| ("InvalidStateError".to_owned(), "The track has ended".to_owned()))?;
            match aries_capture::start_playback(&track) {
                Ok(playback) => Ok(json!({ "playback": playback })),
                Err(error) => Err((error.dom_name().to_owned(), error.message().to_owned())),
            }
        }
        "setPlayback" => {
            let playback = args.get("playback").and_then(Value::as_u64).unwrap_or(0);
            let gain = args.get("gain").and_then(Value::as_f64).unwrap_or(1.0) as f32;
            let paused = args.get("paused").and_then(Value::as_bool).unwrap_or(false);
            aries_capture::set_playback(playback, gain, paused);
            Ok(Value::Null)
        }
        "stopPlayback" => {
            aries_capture::stop_playback(args.get("playback").and_then(Value::as_u64).unwrap_or(0));
            Ok(Value::Null)
        }
        other => Err(("TypeError".into(), format!("unknown capture operation {other}"))),
    }
}

fn parse_video_constraints(v: &Value) -> aries_capture::VideoConstraints {
    let exact = v.get("exact").unwrap_or(&Value::Null);
    let flag = |name: &str| exact.get(name).and_then(Value::as_bool).unwrap_or(false);
    aries_capture::VideoConstraints {
        device_id: v.get("deviceId").and_then(Value::as_str).map(str::to_owned),
        width: v.get("width").and_then(Value::as_u64).map(|n| n as u32),
        height: v.get("height").and_then(Value::as_u64).map(|n| n as u32),
        frame_rate: v.get("frameRate").and_then(Value::as_f64).map(|n| n as u32),
        exact_width: flag("width"),
        exact_height: flag("height"),
        exact_frame_rate: flag("frameRate"),
    }
}

fn parse_user_media(args: &Value) -> aries_capture::UserMediaRequest {
    let video = args.get("video").filter(|v| v.is_object()).map(parse_video_constraints);
    let audio = args.get("audio").filter(|v| v.is_object()).map(|v| aries_capture::AudioConstraints {
        device_id: v.get("deviceId").and_then(Value::as_str).map(str::to_owned),
    });
    aries_capture::UserMediaRequest {
        origin: args.get("origin").and_then(Value::as_str).unwrap_or_default().to_owned(),
        audio,
        video,
    }
}

/// Runs a blocking capture request off the script thread and queues the outcome as a `done` event.
fn spawn_capture<F>(name: &str, req: u64, work: F)
where
    F: FnOnce() -> Result<Vec<std::sync::Arc<aries_capture::Track>>, aries_capture::CaptureError>
        + Send
        + 'static,
{
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let event = match work() {
            Ok(tracks) => json!({
                "type": "done", "req": req, "ok": true,
                "value": { "tracks": tracks.iter().map(|track| json!({
                    "trackId": track.id(), "kind": track.kind().as_str(),
                })).collect::<Vec<_>>() },
            }),
            Err(error) => json!({
                "type": "done", "req": req, "ok": false,
                "error": { "name": error.dom_name(), "message": error.message() },
            }),
        };
        aries_capture::push_event(event);
    });
    if spawned.is_err() {
        aries_capture::push_event(json!({
            "type": "done", "req": req, "ok": false,
            "error": { "name": "AbortError", "message": "Could not start the capture worker" },
        }));
    }
}
