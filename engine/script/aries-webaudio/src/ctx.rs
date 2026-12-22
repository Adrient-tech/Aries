//! Audio contexts: creation, the speaker output pump, suspend/resume/close,
//! offline rendering and decoding.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};
use web_audio_api::context::{
    AudioContext, AudioContextOptions, AudioContextState, BaseAudioContext, ConcreteBaseAudioContext,
    OfflineAudioContext,
};
use web_audio_api::media_streams::MediaStreamTrack;
use web_audio_api::node::{
    AudioNode, AudioNodeOptions, ChannelCountMode, ChannelInterpretation, GainOptions,
    MediaStreamAudioDestinationNode,
};
use web_audio_api::{AudioBuffer, AudioProcessingEvent, PeriodicWave};

use crate::node::Node;
use crate::pulse::PulseStream;
use crate::worklet::{NodeShared, WorkletQueue};
use crate::{WaError, err, int, num, text};

/// How long the output may stay silent before the sound server stream is
/// released.
const IDLE_BEFORE_RELEASE: Duration = Duration::from_secs(5);

pub(crate) enum Kind {
    Online(AudioContext),
    Offline(Mutex<Option<OfflineAudioContext>>),
}

#[derive(Default)]
pub(crate) struct Inner {
    pub(crate) nodes: HashMap<u32, Node>,
    pub(crate) next: u32,
    pub(crate) waves: HashMap<u32, PeriodicWave>,
    pub(crate) next_wave: u32,
    pub(crate) shared: HashMap<u32, Arc<NodeShared>>,
    pub(crate) results: HashMap<u32, Vec<u8>>,
    pub(crate) next_result: u32,
}

pub(crate) struct Ctx {
    pub(crate) id: u32,
    pub(crate) base: ConcreteBaseAudioContext,
    pub(crate) kind: Kind,
    pub(crate) inner: Mutex<Inner>,
    pub(crate) events: Arc<Mutex<Vec<Value>>>,
    pub(crate) queue: Arc<WorkletQueue>,
    pub(crate) scripts: Arc<Mutex<HashMap<u32, AudioProcessingEvent>>>,
    pub(crate) script_token: Arc<AtomicU32>,
    pub(crate) stop: Arc<AtomicBool>,
}

impl Drop for Ctx {
    fn drop(&mut self) {
        // A context the page abandoned must not keep its audio thread, its
        // worklet thread or the sound server stream alive.
        self.stop.store(true, Ordering::Relaxed);
        self.queue.push(crate::worklet::Msg::Shutdown);
        if let Kind::Online(context) = &self.kind
            && BaseAudioContext::state(&self.base) != AudioContextState::Closed
        {
            context.close_sync();
        }
    }
}

pub(crate) fn push_event(events: &Mutex<Vec<Value>>, event: Value) {
    let mut queue = events.lock();
    // A page that never polls must not grow this without bound.
    if queue.len() >= 4096 {
        queue.remove(0);
    }
    queue.push(event);
}

impl Ctx {
    pub(crate) fn sample_rate(&self) -> f32 {
        // The concrete context has a private method with this name, so the
        // trait method is called explicitly.
        BaseAudioContext::sample_rate(&self.base)
    }

    pub(crate) fn state_name(&self) -> &'static str {
        match BaseAudioContext::state(&self.base) {
            AudioContextState::Suspended => "suspended",
            AudioContextState::Running => "running",
            AudioContextState::Closed => "closed",
        }
    }

    pub(crate) fn current_time(&self) -> f64 {
        BaseAudioContext::current_time(&self.base)
    }

    /// Allocates a node id and stores `node` under it.
    pub(crate) fn alloc_id(inner: &mut Inner) -> u32 {
        inner.next += 1;
        inner.next
    }

    pub(crate) fn store_result(inner: &mut Inner, bytes: Vec<u8>) -> u32 {
        inner.next_result += 1;
        let id = inner.next_result;
        inner.results.insert(id, bytes);
        id
    }
}

/// Creates a context from script options.
pub(crate) fn new_context(id: u32, a: &Value) -> Result<Arc<Ctx>, WaError> {
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let mut inner = Inner::default();
    let offline = crate::flag(a, "offline").unwrap_or(false);

    let (kind, base) = if offline {
        let channels = int(a, "channels").unwrap_or(1);
        let length = int(a, "length").unwrap_or(0);
        let rate = num(a, "sampleRate").unwrap_or(44100.0);
        let context = OfflineAudioContext::new(channels, length, rate as f32);
        let base = context.base().clone();
        inner.nodes.insert(0, Node::Dest(BaseAudioContext::destination(&base)));
        (Kind::Offline(Mutex::new(Some(context))), base)
    } else {
        let mut options = AudioContextOptions::default();
        options.sample_rate = num(a, "sampleRate").map(|rate| rate as f32);
        // The graph is rendered by the clock-only backend; the pump below
        // plays the result through PulseAudio.
        options.sink_id = "none".to_owned();
        let context = AudioContext::try_new(options)
            .map_err(|error| err("NotSupportedError", error.to_string()))?;
        let base = context.base().clone();
        let rate = BaseAudioContext::sample_rate(&base);

        // `destination` is a stereo master gain that feeds the pump.
        let config = AudioNodeOptions {
            channel_count: 2,
            channel_count_mode: ChannelCountMode::Explicit,
            channel_interpretation: ChannelInterpretation::Speakers,
        };
        let master = web_audio_api::node::GainNode::new(
            &base,
            GainOptions {
                gain: 1.0,
                audio_node_options: config.clone(),
            },
        );
        let sink = MediaStreamAudioDestinationNode::new(&base, config);
        master.connect(&sink);
        let track = sink.stream().get_tracks()[0].clone();
        let pump_stop = stop.clone();
        std::thread::Builder::new()
            .name("aries-webaudio-out".into())
            .spawn(move || pump(track, rate as u32, pump_stop))
            .map_err(|error| err("NotSupportedError", error.to_string()))?;
        inner.nodes.insert(0, Node::Gain(master));
        // The sink node must outlive the context.
        inner.next = 1;
        inner.nodes.insert(1, Node::StreamDest(sink));
        (Kind::Online(context), base)
    };

    let state_events = events.clone();
    base.set_onstatechange(move |_| push_event(&state_events, json!({"type": "statechange"})));

    Ok(Arc::new(Ctx {
        id,
        base,
        kind,
        inner: Mutex::new(inner),
        events,
        queue: Arc::default(),
        scripts: Arc::default(),
        script_token: Arc::new(AtomicU32::new(1)),
        stop,
    }))
}

/// Plays the destination stream through PulseAudio. The stream is opened when
/// sound first arrives and closed after a few seconds of silence, so an idle
/// page holds no connection to the sound server.
fn pump(track: MediaStreamTrack, rate: u32, stop: Arc<AtomicBool>) {
    let mut stream: Option<PulseStream> = None;
    let mut quiet_frames: u64 = 0;
    let mut retry_at: Option<Instant> = None;
    let mut pending: Vec<f32> = Vec::with_capacity(1024);
    let idle_frames = IDLE_BEFORE_RELEASE.as_secs() * u64::from(rate);
    for item in track.iter() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // An error means the graph was closed.
        let Ok(buffer) = item else { break };
        let frames = buffer.length();
        let channels = buffer.number_of_channels();
        if frames == 0 || channels == 0 {
            continue;
        }
        let left = buffer.get_channel_data(0);
        let right = if channels > 1 { buffer.get_channel_data(1) } else { left };
        let mut peak = 0.0_f32;
        for index in 0..frames {
            let (l, r) = (left[index], right[index]);
            peak = peak.max(l.abs()).max(r.abs());
            pending.push(l);
            pending.push(r);
        }
        if peak < 1e-6 {
            quiet_frames += frames as u64;
        } else {
            quiet_frames = 0;
        }
        if quiet_frames > idle_frames {
            stream = None;
            pending.clear();
            continue;
        }
        if stream.is_none() && quiet_frames == 0 && retry_at.is_none_or(|at| Instant::now() >= at) {
            match PulseStream::open(rate) {
                Ok(opened) => stream = Some(opened),
                Err(error) => {
                    eprintln!("Aries: Web Audio output unavailable ({error})");
                    retry_at = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }
        if stream.is_none() {
            pending.clear();
            continue;
        }
        if pending.len() >= 512 {
            if let Some(open) = stream.as_mut()
                && let Err(error) = open.write(&pending)
            {
                eprintln!("Aries: Web Audio output failed ({error})");
                stream = None;
                retry_at = Some(Instant::now() + Duration::from_secs(5));
            }
            pending.clear();
        }
    }
}

pub(crate) fn resume(ctx: &Ctx) -> Result<(), WaError> {
    match &ctx.kind {
        Kind::Online(context) => {
            context.resume_sync();
            Ok(())
        }
        Kind::Offline(_) => Err(err("InvalidStateError", "an OfflineAudioContext is started with startRendering")),
    }
}

pub(crate) fn suspend(ctx: &Ctx) -> Result<(), WaError> {
    match &ctx.kind {
        Kind::Online(context) => {
            context.suspend_sync();
            Ok(())
        }
        Kind::Offline(_) => Err(err("NotSupportedError", "suspend on an OfflineAudioContext is not supported")),
    }
}

pub(crate) fn close(ctx: &Ctx) -> Result<(), WaError> {
    ctx.stop.store(true, Ordering::Relaxed);
    ctx.queue.push(crate::worklet::Msg::Shutdown);
    match &ctx.kind {
        Kind::Online(context) => {
            context.close_sync();
            Ok(())
        }
        Kind::Offline(_) => Err(err("InvalidStateError", "an OfflineAudioContext cannot be closed")),
    }
}

/// Starts offline rendering on its own thread. The result is announced with a
/// `complete` event.
pub(crate) fn start_rendering(ctx: &Arc<Ctx>) -> Result<(), WaError> {
    let Kind::Offline(slot) = &ctx.kind else {
        return Err(err("InvalidStateError", "only an OfflineAudioContext can render"));
    };
    let mut context = slot
        .lock()
        .take()
        .ok_or_else(|| err("InvalidStateError", "startRendering was already called"))?;
    let shared = ctx.clone();
    std::thread::Builder::new()
        .name("aries-webaudio-render".into())
        .spawn(move || {
            let rendered = context.start_rendering_sync();
            let note = {
                let mut inner = shared.inner.lock();
                let bytes = buffer_bytes(&rendered);
                let result = Ctx::store_result(&mut inner, bytes);
                json!({
                    "type": "complete",
                    "result": result,
                    "sampleRate": rendered.sample_rate(),
                    "numberOfChannels": rendered.number_of_channels(),
                    "length": rendered.length(),
                })
            };
            push_event(&shared.events, note);
        })
        .map_err(|error| err("NotSupportedError", error.to_string()))?;
    Ok(())
}

/// Channel-major raw f32 bytes of a buffer.
pub(crate) fn buffer_bytes(buffer: &AudioBuffer) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(buffer.length() * buffer.number_of_channels() * 4);
    for channel in 0..buffer.number_of_channels() {
        for sample in buffer.get_channel_data(channel) {
            bytes.extend_from_slice(&sample.to_ne_bytes());
        }
    }
    bytes
}

/// Decodes an encoded file on a worker thread and announces it with a
/// `decoded` event.
pub(crate) fn decode(ctx: &Arc<Ctx>, request: u32, bytes: Vec<u8>) {
    let shared = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("aries-webaudio-decode".into())
        .spawn(move || {
            let rate = shared.sample_rate();
            let note = match decode_bytes(&shared, bytes, rate) {
                Ok(buffer) => {
                    let mut inner = shared.inner.lock();
                    let result = Ctx::store_result(&mut inner, buffer_bytes(&buffer));
                    json!({
                        "type": "decoded",
                        "req": request,
                        "ok": true,
                        "result": result,
                        "sampleRate": buffer.sample_rate(),
                        "numberOfChannels": buffer.number_of_channels(),
                        "length": buffer.length(),
                    })
                }
                Err(message) => json!({"type": "decoded", "req": request, "ok": false, "error": message}),
            };
            push_event(&shared.events, note);
        });
    if let Err(error) = spawned {
        push_event(
            &ctx.events,
            json!({"type": "decoded", "req": request, "ok": false, "error": error.to_string()}),
        );
    }
}

fn decode_bytes(ctx: &Ctx, bytes: Vec<u8>, rate: f32) -> Result<AudioBuffer, String> {
    // The browser's FFmpeg decoder handles every codec the media element
    // plays; the built-in decoder covers the common formats without it.
    if let Some(hook) = crate::DECODER.get()
        && let Ok(decoded) = hook(&bytes)
        && !decoded.channels.is_empty()
        && decoded.channels[0].len() > 0
    {
        let channels = decoded
            .channels
            .iter()
            .map(|channel| resample(channel, decoded.sample_rate, rate))
            .collect::<Vec<_>>();
        return Ok(AudioBuffer::from(channels, rate));
    }
    ctx.base
        .decode_audio_data_sync(std::io::Cursor::new(bytes))
        .map_err(|error| error.to_string())
}

/// Linear-interpolation resampling for decoder-hook output.
fn resample(input: &[f32], from: f32, to: f32) -> Vec<f32> {
    if (from - to).abs() < 0.5 || input.len() < 2 {
        return input.to_vec();
    }
    let ratio = f64::from(from) / f64::from(to);
    let length = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    (0..length)
        .map(|index| {
            let position = index as f64 * ratio;
            let base = position.floor() as usize;
            let fraction = (position - base as f64) as f32;
            let a = input[base.min(input.len() - 1)];
            let b = input[(base + 1).min(input.len() - 1)];
            a + (b - a) * fraction
        })
        .collect()
}

pub(crate) fn require_text<'a>(a: &'a Value, key: &str) -> Result<&'a str, WaError> {
    text(a, key).ok_or_else(|| err("TypeError", format!("missing {key}")))
}
