//! Web Audio for Aries.
//!
//! The audio graph, DSP, decoding, offline rendering and speaker output live
//! in the `aries-webaudio` crate, which has no V8 dependency. This module is
//! the thin bridge: one private object with `call(op, json, bytes)` and
//! `captureTrackId(track)`, handed to two private script layers:
//!
//! * `webaudio.js` (Window realm): AudioContext, OfflineAudioContext,
//!   AudioBuffer, every node, AudioParam, AudioListener, PeriodicWave,
//!   AudioWorklet and AudioWorkletNode. The classes replace the earlier
//!   object-model-only ones on the global.
//! * `worklet_scope.js` (the dedicated worker that runs worklet modules): the
//!   AudioWorkletGlobalScope (`registerProcessor`, `AudioWorkletProcessor`,
//!   `sampleRate`, `currentFrame`, `currentTime`) and the processing loop. That
//!   worker has its own OS thread and V8 isolate, separate from the page and
//!   from the real-time graph thread.
//!
//! Hooks (the parent wires them; see the task report):
//! * `install_window_realm` next to `media_capture::install_rtc_capture`.
//! * `install_worklet_realm` at the end of the worker realm bootstrap.

use anyhow::{Context as _, Result};
use aries_webaudio::{Reply, WaError};

use crate::util::{get_private_value, set_private_value, throw_range_error, throw_type_error, v8_string, v8str};

const WINDOW_JS: &str = include_str!("webaudio.js");
const WORKLET_JS: &str = include_str!("worklet_scope.js");
const INSTALLED: &str = "__ariesWebAudioInstalled";
const CAPTURE_TRACK_ID: &str = "__ariesCaptureTrackId";

/// Installs Web Audio into the current Window realm. Safe to call twice.
pub(in crate::context_bootstrap) fn install_window_realm(scope: &mut v8::PinScope<'_, '_>) -> Result<()> {
    let global = scope.get_current_context().global(scope);
    if get_private_value(scope, global, INSTALLED).is_some() {
        return Ok(());
    }
    install_ffmpeg_decoder();
    run_shim(scope, WINDOW_JS, global)?;
    set_private_value(scope, global, INSTALLED, v8::Boolean::new(scope, true).into());
    Ok(())
}

/// Makes `decodeAudioData` use the FFmpeg decoder of aries-video (every codec
/// the media elements play). Without the `webaudio-ffmpeg-decode` feature the
/// engine's built-in decoder is used. `aries_video::decode_audio_file` is the
/// function described in the task report.
#[cfg(feature = "webaudio-ffmpeg-decode")]
fn install_ffmpeg_decoder() {
    fn decode(bytes: &[u8]) -> Result<aries_webaudio::Decoded, String> {
        let decoded = aries_video::decode_audio_file(bytes.to_vec().into()).map_err(|error| format!("{error:#}"))?;
        let channels = decoded.channels.max(1);
        let frames = decoded.samples.len() / channels;
        let mut planar = vec![Vec::with_capacity(frames); channels];
        for frame in decoded.samples.chunks_exact(channels) {
            for (channel, sample) in planar.iter_mut().zip(frame) {
                channel.push(*sample);
            }
        }
        Ok(aries_webaudio::Decoded {
            sample_rate: decoded.sample_rate as f32,
            channels: planar,
        })
    }
    let _ = aries_webaudio::set_decoder(decode);
}

#[cfg(not(feature = "webaudio-ffmpeg-decode"))]
fn install_ffmpeg_decoder() {}

/// Installs the AudioWorkletGlobalScope into the current worker realm. The
/// script does nothing unless the worker was created by an AudioWorklet
/// (its name starts with `aries-audio-worklet:`).
pub(in crate::context_bootstrap) fn install_worklet_realm(scope: &mut v8::PinScope<'_, '_>) -> Result<()> {
    let global = scope.get_current_context().global(scope);
    if get_private_value(scope, global, INSTALLED).is_some() {
        return Ok(());
    }
    run_shim(scope, WORKLET_JS, global)?;
    set_private_value(scope, global, INSTALLED, v8::Boolean::new(scope, true).into());
    Ok(())
}

/// Evaluates a shim source that is a function `(bridge, global) => {...}`.
fn run_shim<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
    global: v8::Local<'s, v8::Object>,
) -> Result<()> {
    let bridge = build_bridge(scope).context("failed to build the Web Audio bridge")?;
    let script = aries_v8_init::code_cache::compile_bootstrap(scope, "webaudio-shim", source)
        .context("failed to compile the Web Audio shim")?;
    let function = crate::script_execution::execute_compiled_script(scope, script)
        .and_then(|value| v8::Local::<v8::Function>::try_from(value).ok())
        .context("the Web Audio shim did not evaluate to a function")?;
    let receiver = v8::undefined(scope);
    crate::script_execution::call_function(scope, function, receiver.into(), &[bridge.into(), global.into()])
        .context("the Web Audio shim threw while installing")?;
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
    add!("captureTrackId", bridge_capture_track_id);
    add!("bindMediaElement", bridge_bind_media_element);
    Ok(bridge)
}

fn throw_audio_error(scope: &mut v8::PinScope<'_, '_>, error: &WaError) {
    match error.name.as_str() {
        "TypeError" => throw_type_error(scope, &error.message),
        "RangeError" => throw_range_error(scope, &error.message),
        "IndexSizeError" => aries_v8_util::throw_dom_exception(scope, "IndexSizeError", &error.message),
        "InvalidStateError" => aries_v8_util::throw_dom_exception(scope, "InvalidStateError", &error.message),
        "InvalidAccessError" => aries_v8_util::throw_dom_exception(scope, "InvalidAccessError", &error.message),
        "NotFoundError" => aries_v8_util::throw_dom_exception(scope, "NotFoundError", &error.message),
        "EncodingError" => aries_v8_util::throw_dom_exception(scope, "EncodingError", &error.message),
        "SyntaxError" => aries_v8_util::throw_dom_exception(scope, "SyntaxError", &error.message),
        _ => aries_v8_util::throw_dom_exception(scope, "NotSupportedError", &error.message),
    }
}

/// `call(op, json, bytes?)`: a JSON string, a `Uint8Array` of raw samples, or
/// `[json, Uint8Array]`. Errors throw the matching DOMException.
fn bridge_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let op = args.get(0).to_rust_string_lossy(scope);
    let payload = args.get(1).to_rust_string_lossy(scope);
    let data = args.get(2);
    let bytes = if data.is_null_or_undefined() {
        None
    } else {
        aries_v8_util::buffer_source_bytes_from_value(scope, data)
    };
    match aries_webaudio::call(&op, &payload, bytes) {
        Ok(Reply::Json(text)) => {
            if let Some(value) = v8_string(scope, &text) {
                rv.set(value.into());
            }
        }
        Ok(Reply::Bytes(bytes)) => {
            if let Some(array) = aries_v8_util::new_uint8_array_from_bytes(scope, bytes) {
                rv.set(array.into());
            }
        }
        Ok(Reply::Pair(header, bytes)) => {
            let header = v8_string(scope, &header);
            let array = aries_v8_util::new_uint8_array_from_bytes(scope, bytes);
            if let (Some(header), Some(array)) = (header, array) {
                let pair = v8::Array::new_with_elements(scope, &[header.into(), array.into()]);
                rv.set(pair.into());
            }
        }
        Err(error) => throw_audio_error(scope, &error),
    }
}

/// `captureTrackId(track) -> number`: the capture track behind a
/// MediaStreamTrack (microphone, remote peer), or 0.
fn bridge_capture_track_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let id = v8::Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|object| aries_webapi_declare::web_api_object_target(scope, object))
        .and_then(|target| get_private_value(scope, target, CAPTURE_TRACK_ID))
        .and_then(|value| value.number_value(scope))
        .unwrap_or(0.0);
    rv.set(v8::Number::new(scope, id).into());
}

/// `bindMediaElement(element, key) -> boolean`: the element's decoded sound
/// goes to the PCM feed `key` (read by its MediaElementAudioSourceNode)
/// instead of the speakers. False when the element has no native playback.
fn bridge_bind_media_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let key = args.get(1).to_rust_string_lossy(scope);
    let bound = v8::Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .is_some_and(|element| bind_media_element(scope, element, key));
    rv.set(v8::Boolean::new(scope, bound).into());
}

#[cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
fn bind_media_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    element: v8::Local<'s, v8::Object>,
    key: String,
) -> bool {
    if key.is_empty() || key.len() > 64 {
        return false;
    }
    let Ok((host, handle)) = crate::native_bridge::node_runtime_and_handle_from_object_or_detached(scope, element)
    else {
        return false;
    };
    if host.is_null() {
        return false;
    }
    // The host outlives the callbacks of its realm.
    unsafe { &mut *host }.capture_media_audio(handle, key);
    true
}

#[cfg(not(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
)))]
fn bind_media_element<'s>(
    _scope: &mut v8::PinScope<'s, '_>,
    _element: v8::Local<'s, v8::Object>,
    _key: String,
) -> bool {
    false
}
