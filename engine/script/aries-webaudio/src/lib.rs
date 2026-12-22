//! Web Audio engine for Aries.
//!
//! This crate has no V8 dependency. The renderer exposes one native function
//! that forwards `(op, json, bytes)` to [`call`]; the Web Audio classes
//! themselves (AudioContext, nodes, AudioParam, AudioWorklet...) are script
//! objects that call it. The audio graph and DSP run on real-time threads
//! inside this crate, the rendered output is played through PulseAudio, and
//! offline contexts render on their own thread.
//!
//! Host hooks:
//! - [`set_decoder`] plugs in the FFmpeg decoder used by `decodeAudioData`.
//! - [`feed_pcm`] pushes decoded PCM into a MediaElementAudioSourceNode or
//!   MediaStreamAudioSourceNode; [`is_captured`] tells the media element
//!   whether its own speaker output must be muted.

mod ctx;
mod node;
mod pulse;
mod worklet;

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use web_audio_api::context::BaseAudioContext;
use web_audio_api::node::AudioNode;
use web_audio_api::{AudioBuffer, AudioParamDescriptor, AutomationRate};

use crate::ctx::{Ctx, Kind, push_event};
use crate::node::Node;
use crate::worklet::Msg;

/// An error script should see as a DOMException (or TypeError/RangeError).
#[derive(Debug, Clone)]
pub struct WaError {
    pub name: String,
    pub message: String,
}

pub(crate) fn err(name: &str, message: impl Into<String>) -> WaError {
    WaError {
        name: name.to_owned(),
        message: message.into(),
    }
}

/// What a call returns to script.
pub enum Reply {
    /// A JSON string.
    Json(String),
    /// Raw bytes (f32 samples in native byte order).
    Bytes(Vec<u8>),
    /// A JSON header and raw bytes.
    Pair(String, Vec<u8>),
}

/// Decoded audio from the host decoder: one `Vec<f32>` per channel.
pub struct Decoded {
    pub sample_rate: f32,
    pub channels: Vec<Vec<f32>>,
}

pub(crate) static DECODER: OnceLock<fn(&[u8]) -> Result<Decoded, String>> = OnceLock::new();

/// Registers the host decoder (FFmpeg) used first by `decodeAudioData`. The
/// built-in decoder is the fallback. Returns false if one was already set.
pub fn set_decoder(decoder: fn(&[u8]) -> Result<Decoded, String>) -> bool {
    DECODER.set(decoder).is_ok()
}

// ---- PCM feeds for media element / media stream sources ------------------

pub(crate) struct Feed {
    queue: Mutex<VecDeque<AudioBuffer>>,
    queued_frames: Mutex<usize>,
    rate: Mutex<f32>,
    captured: AtomicBool,
}

fn feeds() -> &'static Mutex<HashMap<String, Arc<Feed>>> {
    static FEEDS: OnceLock<Mutex<HashMap<String, Arc<Feed>>>> = OnceLock::new();
    FEEDS.get_or_init(Mutex::default)
}

fn feed_entry(key: &str) -> Arc<Feed> {
    feeds()
        .lock()
        .entry(key.to_owned())
        .or_insert_with(|| {
            Arc::new(Feed {
                queue: Mutex::new(VecDeque::new()),
                queued_frames: Mutex::new(0),
                rate: Mutex::new(48_000.0),
                captured: AtomicBool::new(false),
            })
        })
        .clone()
}

/// The feed a source node reads. Marks the key as captured.
pub(crate) fn feed(key: &str) -> Arc<Feed> {
    let entry = feed_entry(key);
    entry.captured.store(true, Ordering::Relaxed);
    entry
}

/// True when a Web Audio source node reads the PCM for `key`. A media element
/// whose audio is captured must not also play to the speakers itself.
pub fn is_captured(key: &str) -> bool {
    feeds()
        .lock()
        .get(key)
        .is_some_and(|entry| entry.captured.load(Ordering::Relaxed))
}

/// Pushes interleaved f32 PCM for the source node registered under `key`.
/// Cheap and non-blocking; at most one second of audio is kept.
pub fn feed_pcm(key: &str, sample_rate: f32, channels: usize, interleaved: &[f32]) {
    if channels == 0 || interleaved.len() < channels || sample_rate <= 0.0 {
        return;
    }
    let entry = feed_entry(key);
    let frames = interleaved.len() / channels;
    let mut planar = vec![Vec::with_capacity(frames); channels.min(32)];
    for frame in interleaved.chunks_exact(channels) {
        for (channel, sample) in planar.iter_mut().zip(frame) {
            channel.push(*sample);
        }
    }
    *entry.rate.lock() = sample_rate;
    let mut queue = entry.queue.lock();
    let mut total = entry.queued_frames.lock();
    queue.push_back(AudioBuffer::from(planar, sample_rate));
    *total += frames;
    while *total > sample_rate as usize {
        match queue.pop_front() {
            Some(old) => *total = total.saturating_sub(old.length()),
            None => break,
        }
    }
}

/// Iterator the audio graph pulls for a fed stream. It never blocks: when no
/// PCM is waiting it yields one render quantum of silence.
pub(crate) struct FeedIter {
    feed: Arc<Feed>,
}

impl FeedIter {
    pub(crate) fn new(feed: Arc<Feed>) -> Self {
        Self { feed }
    }
}

impl Iterator for FeedIter {
    type Item = Result<AudioBuffer, Box<dyn Error + Send + Sync>>;

    fn next(&mut self) -> Option<Self::Item> {
        let next = self.feed.queue.lock().pop_front();
        if let Some(buffer) = &next {
            let mut total = self.feed.queued_frames.lock();
            *total = total.saturating_sub(buffer.length());
        }
        Some(Ok(next.unwrap_or_else(|| {
            let rate = *self.feed.rate.lock();
            AudioBuffer::from(vec![vec![0.0; 128]], rate)
        })))
    }
}

// ---- argument helpers -----------------------------------------------------

pub(crate) fn num(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

pub(crate) fn int(v: &Value, key: &str) -> Option<usize> {
    v.get(key).and_then(Value::as_f64).filter(|n| *n >= 0.0).map(|n| n as usize)
}

pub(crate) fn flag(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool)
}

pub(crate) fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

pub(crate) fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

fn float_bytes(values: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len() * 4);
    for value in values {
        bytes.extend_from_slice(&value.to_ne_bytes());
    }
    bytes
}

// ---- context table ---------------------------------------------------------

fn contexts() -> &'static Mutex<HashMap<u32, Arc<Ctx>>> {
    static CONTEXTS: OnceLock<Mutex<HashMap<u32, Arc<Ctx>>>> = OnceLock::new();
    CONTEXTS.get_or_init(Mutex::default)
}

fn context(a: &Value) -> Result<Arc<Ctx>, WaError> {
    let id = int(a, "ctx").ok_or_else(|| err("TypeError", "missing context id"))? as u32;
    contexts()
        .lock()
        .get(&id)
        .cloned()
        .ok_or_else(|| err("InvalidStateError", "the audio context is gone"))
}

fn json_reply(value: Value) -> Result<Reply, WaError> {
    Ok(Reply::Json(value.to_string()))
}

fn info(ctx: &Ctx) -> Value {
    json!({
        "currentTime": ctx.current_time(),
        "state": ctx.state_name(),
        "sampleRate": ctx.sample_rate(),
    })
}

fn panic_error(payload: Box<dyn Any + Send>) -> WaError {
    const NAMES: [&str; 9] = [
        "IndexSizeError",
        "InvalidStateError",
        "NotSupportedError",
        "InvalidAccessError",
        "RangeError",
        "TypeError",
        "NotFoundError",
        "EncodingError",
        "SyntaxError",
    ];
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_else(|| "audio operation failed".to_owned());
    for name in NAMES {
        if let Some(rest) = message.strip_prefix(name) {
            let rest = rest.trim_start_matches([' ', '-', ':']).to_owned();
            return err(name, rest);
        }
    }
    err("NotSupportedError", message)
}

/// Entry point: runs one operation. `args` is a JSON object; `bytes` carries
/// raw f32 data for operations that take samples.
pub fn call(op: &str, args: &str, bytes: Option<Vec<u8>>) -> Result<Reply, WaError> {
    let parsed: Value = serde_json::from_str(args).map_err(|error| err("TypeError", error.to_string()))?;
    let bytes = bytes.unwrap_or_default();
    // The audio library reports invalid arguments by panicking with the
    // DOMException name in the message; turn those into errors for script.
    catch_unwind(AssertUnwindSafe(|| dispatch(op, &parsed, bytes))).unwrap_or_else(|payload| Err(panic_error(payload)))
}

fn dispatch(op: &str, a: &Value, bytes: Vec<u8>) -> Result<Reply, WaError> {
    match op {
        "ctx.new" => {
            static NEXT: AtomicU32 = AtomicU32::new(1);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let created = ctx::new_context(id, a)?;
            let offline = matches!(created.kind, Kind::Offline(_));
            let rate = created.sample_rate();
            let reply = json!({
                "id": id,
                "sampleRate": rate,
                "state": created.state_name(),
                "baseLatency": 128.0 / f64::from(rate),
                "outputLatency": if offline { 0.0 } else { 0.04 },
            });
            contexts().lock().insert(id, created);
            json_reply(reply)
        }
        "ctx.info" => {
            let ctx = context(a)?;
            json_reply(info(&ctx))
        }
        "ctx.resume" => {
            let ctx = context(a)?;
            ctx::resume(&ctx)?;
            json_reply(info(&ctx))
        }
        "ctx.suspend" => {
            let ctx = context(a)?;
            ctx::suspend(&ctx)?;
            json_reply(info(&ctx))
        }
        "ctx.close" => {
            let ctx = context(a)?;
            ctx::close(&ctx)?;
            json_reply(info(&ctx))
        }
        "ctx.release" => {
            let id = int(a, "ctx").unwrap_or(0) as u32;
            contexts().lock().remove(&id);
            json_reply(Value::Null)
        }
        "ctx.render" => {
            let ctx = context(a)?;
            ctx::start_rendering(&ctx)?;
            json_reply(Value::Null)
        }
        "ctx.decode" => {
            let ctx = context(a)?;
            ctx::decode(&ctx, int(a, "req").unwrap_or(0) as u32, bytes);
            json_reply(Value::Null)
        }
        "ctx.wave" => {
            let ctx = context(a)?;
            let wave = node::periodic_wave(&ctx.base, a)?;
            let mut inner = ctx.inner.lock();
            inner.next_wave += 1;
            let id = inner.next_wave;
            inner.waves.insert(id, wave);
            json_reply(json!({ "id": id }))
        }
        "poll" => {
            let mut all = Vec::new();
            for (id, ctx) in contexts().lock().iter() {
                let mut queue = ctx.events.lock();
                for mut event in queue.drain(..) {
                    event["ctx"] = json!(id);
                    all.push(event);
                }
            }
            json_reply(Value::Array(all))
        }
        "result.take" => {
            let ctx = context(a)?;
            let id = int(a, "result").unwrap_or(0) as u32;
            let data = ctx
                .inner
                .lock()
                .results
                .remove(&id)
                .ok_or_else(|| err("InvalidStateError", "the result was already taken"))?;
            Ok(Reply::Bytes(data))
        }
        "node.create" => {
            let ctx = context(a)?;
            let kind = ctx::require_text(a, "kind")?;
            let options = a.get("options").cloned().unwrap_or(Value::Null);
            let mut guard = ctx.inner.lock();
            let inner = &mut *guard;
            let id = Ctx::alloc_id(inner);
            let created = node::create(&ctx, inner, id, kind, &options, &bytes)?;
            let mut reply = created.describe();
            reply["id"] = json!(id);
            inner.nodes.insert(id, created);
            json_reply(reply)
        }
        "node.release" => {
            let ctx = context(a)?;
            let id = int(a, "node").unwrap_or(0) as u32;
            // On an online context ids 0 and 1 are the output chain; on an
            // offline one only id 0 (the destination) is special.
            let reserved = if matches!(ctx.kind, Kind::Online(_)) { 1 } else { 0 };
            if id > reserved {
                let mut inner = ctx.inner.lock();
                inner.nodes.remove(&id);
                if inner.shared.remove(&id).is_some() {
                    ctx.queue.push(Msg::Destroy { node: id });
                }
            }
            json_reply(Value::Null)
        }
        "node.connect" => connect(a, true),
        "node.disconnect" => connect(a, false),
        "node.set" => {
            let ctx = context(a)?;
            let id = int(a, "node").unwrap_or(0) as u32;
            let mut guard = ctx.inner.lock();
            let inner = &mut *guard;
            let target = inner
                .nodes
                .get_mut(&id)
                .ok_or_else(|| err("InvalidStateError", "the node was released"))?;
            let value = a.get("value").cloned().unwrap_or(Value::Null);
            node::set_property(target, &inner.waves, ctx::require_text(a, "prop")?, &value, &bytes)?;
            json_reply(Value::Null)
        }
        "node.start" | "node.stop" => {
            let ctx = context(a)?;
            let id = int(a, "node").unwrap_or(0) as u32;
            let mut inner = ctx.inner.lock();
            let target = inner
                .nodes
                .get_mut(&id)
                .ok_or_else(|| err("InvalidStateError", "the node was released"))?;
            node::start_stop(target, op == "node.start", a)?;
            json_reply(Value::Null)
        }
        "node.get" => {
            let ctx = context(a)?;
            let id = int(a, "node").unwrap_or(0) as u32;
            let inner = ctx.inner.lock();
            match (inner.nodes.get(&id), ctx::require_text(a, "prop")?) {
                (Some(Node::Comp(n)), "reduction") => json_reply(json!(n.reduction())),
                (Some(Node::BufSrc(n)), "position") => json_reply(json!(n.position())),
                (Some(Node::Analyser(n)), "frequencyBinCount") => json_reply(json!(n.frequency_bin_count())),
                (Some(Node::Analyser(n)), "fftSize") => json_reply(json!(n.fft_size())),
                _ => Err(err("NotSupportedError", "unsupported property")),
            }
        }
        "param" => param_op(a, &bytes),
        "analyser" => {
            let ctx = context(a)?;
            let id = int(a, "node").unwrap_or(0) as u32;
            let length = int(a, "length").unwrap_or(0);
            let mut inner = ctx.inner.lock();
            let Some(Node::Analyser(analyser)) = inner.nodes.get_mut(&id) else {
                return Err(err("InvalidStateError", "not an AnalyserNode"));
            };
            match ctx::require_text(a, "kind")? {
                "floatTime" => {
                    let mut out = vec![0.0_f32; length];
                    analyser.get_float_time_domain_data(&mut out);
                    Ok(Reply::Bytes(float_bytes(&out)))
                }
                "byteTime" => {
                    let mut out = vec![0_u8; length];
                    analyser.get_byte_time_domain_data(&mut out);
                    Ok(Reply::Bytes(out))
                }
                "floatFrequency" => {
                    let mut out = vec![0.0_f32; length];
                    analyser.get_float_frequency_data(&mut out);
                    Ok(Reply::Bytes(float_bytes(&out)))
                }
                "byteFrequency" => {
                    let mut out = vec![0_u8; length];
                    analyser.get_byte_frequency_data(&mut out);
                    Ok(Reply::Bytes(out))
                }
                other => Err(err("TypeError", format!("unknown analyser read {other}"))),
            }
        }
        "response" => {
            let ctx = context(a)?;
            let id = int(a, "node").unwrap_or(0) as u32;
            let frequencies = floats(&bytes);
            let mut magnitude = vec![0.0_f32; frequencies.len()];
            let mut phase = vec![0.0_f32; frequencies.len()];
            let inner = ctx.inner.lock();
            match inner.nodes.get(&id) {
                Some(Node::Biquad(n)) => n.get_frequency_response(&frequencies, &mut magnitude, &mut phase),
                Some(Node::Iir(n)) => n.get_frequency_response(&frequencies, &mut magnitude, &mut phase),
                _ => return Err(err("InvalidStateError", "the node has no frequency response")),
            }
            magnitude.extend(phase);
            Ok(Reply::Bytes(float_bytes(&magnitude)))
        }
        "script.input" => {
            let ctx = context(a)?;
            let token = int(a, "token").unwrap_or(0) as u32;
            let scripts = ctx.scripts.lock();
            let event = scripts
                .get(&token)
                .ok_or_else(|| err("InvalidStateError", "the audio processing event expired"))?;
            Ok(Reply::Bytes(ctx::buffer_bytes(&event.input_buffer)))
        }
        "script.output" => {
            let ctx = context(a)?;
            let token = int(a, "token").unwrap_or(0) as u32;
            let mut scripts = ctx.scripts.lock();
            let event = scripts
                .get_mut(&token)
                .ok_or_else(|| err("InvalidStateError", "the audio processing event expired"))?;
            let samples = floats(&bytes);
            let length = event.output_buffer.length();
            for channel in 0..event.output_buffer.number_of_channels() {
                let start = channel * length;
                if samples.len() >= start + length {
                    event.output_buffer.copy_to_channel(&samples[start..start + length], channel);
                }
            }
            json_reply(Value::Null)
        }
        "script.done" => {
            // Dropping the event sends the output buffer to the graph.
            let ctx = context(a)?;
            let token = int(a, "token").unwrap_or(0) as u32;
            ctx.scripts.lock().remove(&token);
            json_reply(Value::Null)
        }
        "capture.bind" => {
            // Routes a capture track's audio (microphone, remote peer) into
            // the PCM feed that a MediaStreamAudioSourceNode reads.
            #[cfg(feature = "capture")]
            {
                let key = ctx::require_text(a, "key")?.to_owned();
                let id = num(a, "track").unwrap_or(0.0) as u64;
                let track = aries_capture::lookup_track(id)
                    .ok_or_else(|| err("InvalidStateError", "the capture track has ended"))?;
                let receiver = track.subscribe_audio();
                std::thread::Builder::new()
                    .name("aries-webaudio-capture".into())
                    .spawn(move || {
                        while let Ok(chunk) = receiver.recv() {
                            feed_pcm(&key, chunk.sample_rate as f32, usize::from(chunk.channels), &chunk.samples);
                        }
                    })
                    .map_err(|error| err("NotSupportedError", error.to_string()))?;
                json_reply(Value::Null)
            }
            #[cfg(not(feature = "capture"))]
            {
                Err(err("NotSupportedError", "capture tracks are not built in"))
            }
        }
        "feed" => {
            let key = ctx::require_text(a, "key")?;
            let rate = num(a, "sampleRate").unwrap_or(48_000.0) as f32;
            feed_pcm(key, rate, int(a, "channels").unwrap_or(1), &floats(&bytes));
            json_reply(Value::Null)
        }
        op if op.starts_with("wl.") => worklet_op(op, a, &bytes),
        other => Err(err("NotSupportedError", format!("unknown operation {other}"))),
    }
}

fn connect(a: &Value, connect: bool) -> Result<Reply, WaError> {
    let ctx = context(a)?;
    let from = int(a, "from").unwrap_or(0) as u32;
    let output = int(a, "output");
    let input = int(a, "input");
    let inner = ctx.inner.lock();
    let source = inner
        .nodes
        .get(&from)
        .and_then(Node::as_node)
        .ok_or_else(|| err("InvalidStateError", "the node was released"))?;
    let destination: Option<&dyn AudioNode> = match int(a, "to") {
        Some(to) => {
            let target = inner
                .nodes
                .get(&(to as u32))
                .ok_or_else(|| err("InvalidStateError", "the destination was released"))?;
            match text(a, "toParam") {
                Some(name) => Some(target.param(name)?),
                None => Some(
                    target
                        .as_node()
                        .ok_or_else(|| err("InvalidAccessError", "the destination cannot receive audio"))?,
                ),
            }
        }
        None => None,
    };
    if connect {
        let destination = destination.ok_or_else(|| err("TypeError", "connect needs a destination"))?;
        source.connect_from_output_to_input(destination, output.unwrap_or(0), input.unwrap_or(0));
    } else {
        match (destination, output, input) {
            (None, None, _) => source.disconnect(),
            (None, Some(output), _) => source.disconnect_output(output),
            (Some(destination), None, None) => source.disconnect_dest(destination),
            (Some(destination), Some(output), None) => source.disconnect_dest_from_output(destination, output),
            (Some(destination), output, Some(input)) => {
                source.disconnect_dest_from_output_to_input(destination, output.unwrap_or(0), input)
            }
        }
    }
    json_reply(Value::Null)
}

fn param_op(a: &Value, bytes: &[u8]) -> Result<Reply, WaError> {
    let ctx = context(a)?;
    let id = int(a, "node").unwrap_or(0) as u32;
    let inner = ctx.inner.lock();
    let target = inner
        .nodes
        .get(&id)
        .ok_or_else(|| err("InvalidStateError", "the node was released"))?;
    let param = target.param(ctx::require_text(a, "param")?)?;
    let value = num(a, "value").unwrap_or(0.0) as f32;
    let time = num(a, "time").unwrap_or(0.0);
    match ctx::require_text(a, "action")? {
        "get" => return json_reply(json!(param.value())),
        "set" => {
            param.set_value(value);
        }
        "setValueAtTime" => {
            param.set_value_at_time(value, time);
        }
        "linearRamp" => {
            param.linear_ramp_to_value_at_time(value, time);
        }
        "exponentialRamp" => {
            param.exponential_ramp_to_value_at_time(value, time);
        }
        "setTarget" => {
            param.set_target_at_time(value, time, num(a, "timeConstant").unwrap_or(0.0));
        }
        "cancel" => {
            param.cancel_scheduled_values(time);
        }
        "cancelAndHold" => {
            param.cancel_and_hold_at_time(time);
        }
        "curve" => {
            param.set_value_curve_at_time(&floats(bytes), time, num(a, "duration").unwrap_or(0.0));
        }
        "rate" => {
            param.set_automation_rate(match text(a, "rate") {
                Some("k-rate") => AutomationRate::K,
                _ => AutomationRate::A,
            });
        }
        other => return Err(err("TypeError", format!("unknown AudioParam action {other}"))),
    }
    json_reply(Value::Null)
}

/// Operations used by the AudioWorklet realm and its nodes.
fn worklet_op(op: &str, a: &Value, bytes: &[u8]) -> Result<Reply, WaError> {
    let ctx = context(a)?;
    match op {
        // Worklet thread: next message for this context.
        "wl.next" => {
            let wait = Duration::from_millis(num(a, "timeout").unwrap_or(20.0).clamp(0.0, 1000.0) as u64);
            match ctx.queue.next(wait) {
                None => json_reply(Value::Null),
                Some(Msg::Construct { node, name, options }) => {
                    json_reply(json!({"t": "construct", "node": node, "name": name, "options": options}))
                }
                Some(Msg::Port { node, message }) => {
                    json_reply(json!({"t": "port", "node": node, "message": message}))
                }
                Some(Msg::Destroy { node }) => json_reply(json!({"t": "destroy", "node": node})),
                Some(Msg::Process { header, data }) => Ok(Reply::Pair(header, data)),
                Some(Msg::Module { url, request }) => {
                    json_reply(json!({"t": "module", "url": url, "req": request}))
                }
                Some(Msg::Shutdown) => json_reply(json!({"t": "shutdown"})),
            }
        }
        // Worklet thread: a processed block for a node.
        "wl.out" => {
            let node = int(a, "node").unwrap_or(0) as u32;
            let shared = ctx.inner.lock().shared.get(&node).cloned();
            if let Some(shared) = shared {
                let samples = floats(bytes);
                let shape: Vec<usize> = a
                    .get("outputs")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(Value::as_u64).map(|n| n as usize).collect())
                    .unwrap_or_default();
                let frames = int(a, "frames").unwrap_or(128).max(1);
                let mut outputs = Vec::with_capacity(shape.len());
                let mut cursor = 0;
                for channels in shape {
                    let mut output = Vec::with_capacity(channels);
                    for _ in 0..channels {
                        let end = (cursor + frames).min(samples.len());
                        output.push(samples[cursor.min(end)..end].to_vec());
                        cursor += frames;
                    }
                    outputs.push(output);
                }
                shared.finish(outputs, flag(a, "keep").unwrap_or(true));
            }
            json_reply(Value::Null)
        }
        // Worklet thread -> page: a port message from a processor.
        "wl.post" => {
            push_event(
                &ctx.events,
                json!({
                    "type": "workletmessage",
                    "node": int(a, "node").unwrap_or(0),
                    "message": text(a, "message").unwrap_or("null"),
                }),
            );
            json_reply(Value::Null)
        }
        // Page -> worklet thread: a port message for a processor.
        "wl.port" => {
            ctx.queue.push(Msg::Port {
                node: int(a, "node").unwrap_or(0) as u32,
                message: text(a, "message").unwrap_or("null").to_owned(),
            });
            json_reply(Value::Null)
        }
        // Worklet thread: registerProcessor.
        "wl.register" => {
            let name = ctx::require_text(a, "name")?.to_owned();
            let descriptors = a
                .get("descriptors")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|item| {
                            Some(AudioParamDescriptor {
                                name: text(item, "name")?.to_owned(),
                                automation_rate: if text(item, "automationRate") == Some("k-rate") {
                                    AutomationRate::K
                                } else {
                                    AutomationRate::A
                                },
                                default_value: num(item, "defaultValue").unwrap_or(0.0) as f32,
                                min_value: num(item, "minValue").unwrap_or(f64::from(f32::MIN)) as f32,
                                max_value: num(item, "maxValue").unwrap_or(f64::from(f32::MAX)) as f32,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            ctx.queue.descriptors.lock().insert(name.clone(), descriptors);
            push_event(&ctx.events, json!({"type": "registered", "name": name}));
            json_reply(Value::Null)
        }
        // Worklet thread: the module finished evaluating (or failed).
        "wl.loaded" => {
            push_event(
                &ctx.events,
                json!({
                    "type": "moduleloaded",
                    "req": int(a, "req").unwrap_or(0),
                    "ok": flag(a, "ok").unwrap_or(false),
                    "error": text(a, "error").unwrap_or(""),
                }),
            );
            json_reply(Value::Null)
        }
        // Worklet thread: a processor threw.
        "wl.error" => {
            push_event(
                &ctx.events,
                json!({
                    "type": "processorerror",
                    "node": int(a, "node").unwrap_or(0),
                    "message": text(a, "message").unwrap_or(""),
                }),
            );
            json_reply(Value::Null)
        }
        // Page -> worklet thread: evaluate a module.
        "wl.module" => {
            ctx.queue.push(Msg::Module {
                url: ctx::require_text(a, "url")?.to_owned(),
                request: int(a, "req").unwrap_or(0) as u32,
            });
            json_reply(Value::Null)
        }
        "wl.shutdown" => {
            ctx.queue.push(Msg::Shutdown);
            json_reply(Value::Null)
        }
        other => Err(err("NotSupportedError", format!("unknown operation {other}"))),
    }
}
