//! Audio nodes: creation from script options, property setters, automation and
//! start/stop. Every node of every context lives in the context's node table
//! and is addressed by a small integer id.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use web_audio_api::context::{BaseAudioContext, ConcreteBaseAudioContext};
use web_audio_api::media_streams::{MediaStream, MediaStreamTrack};
use web_audio_api::node::{
    AnalyserOptions, AudioBufferSourceNode, AudioBufferSourceOptions, AudioNode, AudioNodeOptions,
    AudioScheduledSourceNode, BiquadFilterNode, BiquadFilterOptions, BiquadFilterType,
    ChannelCountMode, ChannelInterpretation, ChannelMergerOptions, ChannelSplitterOptions,
    ConstantSourceOptions, ConvolverNode, ConvolverOptions, DelayOptions, DistanceModelType,
    DynamicsCompressorOptions, GainOptions, IIRFilterOptions, MediaStreamAudioDestinationNode,
    MediaStreamAudioSourceOptions, OscillatorNode, OscillatorOptions, OscillatorType, OverSampleType,
    PannerOptions, PanningModelType, ScriptProcessorNode, StereoPannerOptions, WaveShaperNode,
    WaveShaperOptions,
};
use web_audio_api::worklet::{AudioWorkletNode, AudioWorkletNodeOptions};
use web_audio_api::{AudioBuffer, AudioListener, AudioParam, AutomationRate, PeriodicWave, PeriodicWaveOptions};

use crate::ctx::{Ctx, Inner, push_event};
use crate::worklet::{JsProcessor, Msg, NodeShared, ProcessorOptions, set_pending_descriptors};
use crate::{WaError, err, flag, floats, int, num, text};

pub(crate) enum Node {
    Gain(web_audio_api::node::GainNode),
    Osc(OscillatorNode),
    BufSrc(AudioBufferSourceNode),
    Const(web_audio_api::node::ConstantSourceNode),
    Biquad(BiquadFilterNode),
    Delay(web_audio_api::node::DelayNode),
    Conv(ConvolverNode),
    Comp(web_audio_api::node::DynamicsCompressorNode),
    Shaper(WaveShaperNode),
    Pan(web_audio_api::node::StereoPannerNode),
    Panner(web_audio_api::node::PannerNode),
    Analyser(web_audio_api::node::AnalyserNode),
    Split(web_audio_api::node::ChannelSplitterNode),
    Merge(web_audio_api::node::ChannelMergerNode),
    Iir(web_audio_api::node::IIRFilterNode),
    StreamDest(MediaStreamAudioDestinationNode),
    StreamSrc(web_audio_api::node::MediaStreamAudioSourceNode),
    Worklet(AudioWorkletNode),
    Script(ScriptProcessorNode),
    Dest(web_audio_api::node::AudioDestinationNode),
    Listener(AudioListener),
}

impl Node {
    pub(crate) fn as_node(&self) -> Option<&dyn AudioNode> {
        let node: &dyn AudioNode = match self {
            Node::Gain(n) => n,
            Node::Osc(n) => n,
            Node::BufSrc(n) => n,
            Node::Const(n) => n,
            Node::Biquad(n) => n,
            Node::Delay(n) => n,
            Node::Conv(n) => n,
            Node::Comp(n) => n,
            Node::Shaper(n) => n,
            Node::Pan(n) => n,
            Node::Panner(n) => n,
            Node::Analyser(n) => n,
            Node::Split(n) => n,
            Node::Merge(n) => n,
            Node::Iir(n) => n,
            Node::StreamDest(n) => n,
            Node::StreamSrc(n) => n,
            Node::Worklet(n) => n,
            Node::Script(n) => n,
            Node::Dest(n) => n,
            Node::Listener(_) => return None,
        };
        Some(node)
    }

    /// Named AudioParams of the node.
    pub(crate) fn params(&self) -> Vec<(String, &AudioParam)> {
        let list: Vec<(&str, &AudioParam)> = match self {
            Node::Gain(n) => vec![("gain", n.gain())],
            Node::Osc(n) => vec![("frequency", n.frequency()), ("detune", n.detune())],
            Node::BufSrc(n) => vec![("playbackRate", n.playback_rate()), ("detune", n.detune())],
            Node::Const(n) => vec![("offset", n.offset())],
            Node::Biquad(n) => vec![
                ("frequency", n.frequency()),
                ("detune", n.detune()),
                ("Q", n.q()),
                ("gain", n.gain()),
            ],
            Node::Delay(n) => vec![("delayTime", n.delay_time())],
            Node::Comp(n) => vec![
                ("threshold", n.threshold()),
                ("knee", n.knee()),
                ("ratio", n.ratio()),
                ("attack", n.attack()),
                ("release", n.release()),
            ],
            Node::Pan(n) => vec![("pan", n.pan())],
            Node::Panner(n) => vec![
                ("positionX", n.position_x()),
                ("positionY", n.position_y()),
                ("positionZ", n.position_z()),
                ("orientationX", n.orientation_x()),
                ("orientationY", n.orientation_y()),
                ("orientationZ", n.orientation_z()),
            ],
            Node::Listener(n) => vec![
                ("positionX", n.position_x()),
                ("positionY", n.position_y()),
                ("positionZ", n.position_z()),
                ("forwardX", n.forward_x()),
                ("forwardY", n.forward_y()),
                ("forwardZ", n.forward_z()),
                ("upX", n.up_x()),
                ("upY", n.up_y()),
                ("upZ", n.up_z()),
            ],
            Node::Worklet(n) => {
                return n
                    .parameters()
                    .iter()
                    .map(|(name, param)| (name.clone(), param))
                    .collect();
            }
            _ => Vec::new(),
        };
        list.into_iter().map(|(name, param)| (name.to_owned(), param)).collect()
    }

    pub(crate) fn param(&self, name: &str) -> Result<&AudioParam, WaError> {
        self.params()
            .into_iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, param)| param)
            .ok_or_else(|| err("NotFoundError", format!("no AudioParam named {name}")))
    }

    /// Shape of the node as script sees it at creation.
    pub(crate) fn describe(&self) -> Value {
        let mut params = serde_json::Map::new();
        for (name, param) in self.params() {
            params.insert(
                name,
                json!({
                    "default": param.default_value(),
                    "min": param.min_value(),
                    "max": param.max_value(),
                    "value": param.value(),
                    "rate": match param.automation_rate() {
                        AutomationRate::A => "a-rate",
                        AutomationRate::K => "k-rate",
                    },
                }),
            );
        }
        match self.as_node() {
            Some(node) => json!({
                "numberOfInputs": node.number_of_inputs(),
                "numberOfOutputs": node.number_of_outputs(),
                "channelCount": node.channel_count(),
                "channelCountMode": match node.channel_count_mode() {
                    ChannelCountMode::Max => "max",
                    ChannelCountMode::ClampedMax => "clamped-max",
                    ChannelCountMode::Explicit => "explicit",
                },
                "channelInterpretation": match node.channel_interpretation() {
                    ChannelInterpretation::Speakers => "speakers",
                    ChannelInterpretation::Discrete => "discrete",
                },
                "params": params,
            }),
            None => json!({
                "numberOfInputs": 0,
                "numberOfOutputs": 0,
                "params": params,
            }),
        }
    }
}

/// Reads the AudioNodeOptions members present in `o` over `base`.
fn node_options(o: &Value, mut base: AudioNodeOptions) -> AudioNodeOptions {
    if let Some(count) = num(o, "channelCount") {
        base.channel_count = count as usize;
    }
    match text(o, "channelCountMode") {
        Some("max") => base.channel_count_mode = ChannelCountMode::Max,
        Some("clamped-max") => base.channel_count_mode = ChannelCountMode::ClampedMax,
        Some("explicit") => base.channel_count_mode = ChannelCountMode::Explicit,
        _ => {}
    }
    match text(o, "channelInterpretation") {
        Some("speakers") => base.channel_interpretation = ChannelInterpretation::Speakers,
        Some("discrete") => base.channel_interpretation = ChannelInterpretation::Discrete,
        _ => {}
    }
    base
}

/// Builds an AudioBuffer from a script buffer description and its raw f32
/// channel data (channels stored one after another).
pub(crate) fn buffer_from(description: &Value, bytes: &[u8]) -> Result<AudioBuffer, WaError> {
    let rate = num(description, "sampleRate").ok_or_else(|| err("TypeError", "buffer needs a sampleRate"))?;
    let channels = int(description, "numberOfChannels").unwrap_or(1);
    let length = int(description, "length").unwrap_or(0);
    let samples = floats(bytes);
    if channels == 0 || length == 0 || samples.len() < channels * length {
        return Err(err("TypeError", "buffer data does not match its description"));
    }
    let data: Vec<Vec<f32>> = (0..channels)
        .map(|channel| samples[channel * length..(channel + 1) * length].to_vec())
        .collect();
    Ok(AudioBuffer::from(data, rate as f32))
}

fn number_list(value: Option<&Value>) -> Vec<f64> {
    value
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default()
}

fn watch_ended<N: AudioScheduledSourceNode>(node: &N, ctx: &Ctx, id: u32) {
    let events = ctx.events.clone();
    node.set_onended(move |_| push_event(&events, json!({"type": "ended", "node": id})));
}

/// Creates one node of `kind` and returns it.
pub(crate) fn create(
    ctx: &Arc<Ctx>,
    inner: &mut Inner,
    id: u32,
    kind: &str,
    o: &Value,
    bytes: &[u8],
) -> Result<Node, WaError> {
    let base: &ConcreteBaseAudioContext = &ctx.base;
    Ok(match kind {
        "gain" => {
            let mut p = GainOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(gain) = num(o, "gain") {
                p.gain = gain as f32;
            }
            Node::Gain(web_audio_api::node::GainNode::new(base, p))
        }
        "oscillator" => {
            let mut p = OscillatorOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(name) = text(o, "type") {
                p.type_ = oscillator_type(name)?;
            }
            if let Some(v) = num(o, "frequency") {
                p.frequency = v as f32;
            }
            if let Some(v) = num(o, "detune") {
                p.detune = v as f32;
            }
            if let Some(wave) = int(o, "periodicWave") {
                p.periodic_wave = inner.waves.get(&(wave as u32)).cloned();
            }
            let node = OscillatorNode::new(base, p);
            watch_ended(&node, ctx, id);
            Node::Osc(node)
        }
        "bufferSource" => {
            let mut p = AudioBufferSourceOptions::default();
            if let Some(buffer) = o.get("buffer").filter(|v| v.is_object()) {
                p.buffer = Some(buffer_from(buffer, bytes)?);
            }
            if let Some(v) = num(o, "detune") {
                p.detune = v as f32;
            }
            if let Some(v) = flag(o, "loop") {
                p.loop_ = v;
            }
            if let Some(v) = num(o, "loopStart") {
                p.loop_start = v;
            }
            if let Some(v) = num(o, "loopEnd") {
                p.loop_end = v;
            }
            if let Some(v) = num(o, "playbackRate") {
                p.playback_rate = v as f32;
            }
            let node = AudioBufferSourceNode::new(base, p);
            watch_ended(&node, ctx, id);
            Node::BufSrc(node)
        }
        "constantSource" => {
            let mut p = ConstantSourceOptions::default();
            if let Some(v) = num(o, "offset") {
                p.offset = v as f32;
            }
            let node = web_audio_api::node::ConstantSourceNode::new(base, p);
            watch_ended(&node, ctx, id);
            Node::Const(node)
        }
        "biquad" => {
            let mut p = BiquadFilterOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(name) = text(o, "type") {
                p.type_ = biquad_type(name)?;
            }
            if let Some(v) = num(o, "frequency") {
                p.frequency = v as f32;
            }
            if let Some(v) = num(o, "detune") {
                p.detune = v as f32;
            }
            if let Some(v) = num(o, "Q") {
                p.q = v as f32;
            }
            if let Some(v) = num(o, "gain") {
                p.gain = v as f32;
            }
            Node::Biquad(BiquadFilterNode::new(base, p))
        }
        "delay" => {
            let mut p = DelayOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(v) = num(o, "maxDelayTime") {
                p.max_delay_time = v;
            }
            if let Some(v) = num(o, "delayTime") {
                p.delay_time = v;
            }
            Node::Delay(web_audio_api::node::DelayNode::new(base, p))
        }
        "convolver" => {
            let mut p = ConvolverOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(buffer) = o.get("buffer").filter(|v| v.is_object()) {
                p.buffer = Some(buffer_from(buffer, bytes)?);
            }
            if let Some(v) = flag(o, "disableNormalization") {
                p.disable_normalization = v;
            }
            Node::Conv(ConvolverNode::new(base, p))
        }
        "compressor" => {
            let mut p = DynamicsCompressorOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(v) = num(o, "attack") {
                p.attack = v as f32;
            }
            if let Some(v) = num(o, "knee") {
                p.knee = v as f32;
            }
            if let Some(v) = num(o, "ratio") {
                p.ratio = v as f32;
            }
            if let Some(v) = num(o, "release") {
                p.release = v as f32;
            }
            if let Some(v) = num(o, "threshold") {
                p.threshold = v as f32;
            }
            Node::Comp(web_audio_api::node::DynamicsCompressorNode::new(base, p))
        }
        "waveShaper" => {
            let mut p = WaveShaperOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            let curve = number_list(o.get("curve"));
            if !curve.is_empty() {
                p.curve = Some(curve.into_iter().map(|v| v as f32).collect());
            }
            if let Some(name) = text(o, "oversample") {
                p.oversample = oversample(name)?;
            }
            Node::Shaper(WaveShaperNode::new(base, p))
        }
        "stereoPanner" => {
            let mut p = StereoPannerOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(v) = num(o, "pan") {
                p.pan = v as f32;
            }
            Node::Pan(web_audio_api::node::StereoPannerNode::new(base, p))
        }
        "panner" => {
            let mut p = PannerOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(name) = text(o, "panningModel") {
                p.panning_model = panning_model(name)?;
            }
            if let Some(name) = text(o, "distanceModel") {
                p.distance_model = distance_model(name)?;
            }
            for (key, field) in [
                ("positionX", &mut p.position_x),
                ("positionY", &mut p.position_y),
                ("positionZ", &mut p.position_z),
                ("orientationX", &mut p.orientation_x),
                ("orientationY", &mut p.orientation_y),
                ("orientationZ", &mut p.orientation_z),
            ] {
                if let Some(v) = num(o, key) {
                    *field = v as f32;
                }
            }
            for (key, field) in [
                ("refDistance", &mut p.ref_distance),
                ("maxDistance", &mut p.max_distance),
                ("rolloffFactor", &mut p.rolloff_factor),
                ("coneInnerAngle", &mut p.cone_inner_angle),
                ("coneOuterAngle", &mut p.cone_outer_angle),
                ("coneOuterGain", &mut p.cone_outer_gain),
            ] {
                if let Some(v) = num(o, key) {
                    *field = v;
                }
            }
            Node::Panner(web_audio_api::node::PannerNode::new(base, p))
        }
        "analyser" => {
            let mut p = AnalyserOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(v) = int(o, "fftSize") {
                p.fft_size = v;
            }
            if let Some(v) = num(o, "minDecibels") {
                p.min_decibels = v;
            }
            if let Some(v) = num(o, "maxDecibels") {
                p.max_decibels = v;
            }
            if let Some(v) = num(o, "smoothingTimeConstant") {
                p.smoothing_time_constant = v;
            }
            Node::Analyser(web_audio_api::node::AnalyserNode::new(base, p))
        }
        "splitter" => {
            let mut p = ChannelSplitterOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(v) = int(o, "numberOfOutputs") {
                p.number_of_outputs = v;
            }
            Node::Split(web_audio_api::node::ChannelSplitterNode::new(base, p))
        }
        "merger" => {
            let mut p = ChannelMergerOptions::default();
            p.audio_node_options = node_options(o, p.audio_node_options.clone());
            if let Some(v) = int(o, "numberOfInputs") {
                p.number_of_inputs = v;
            }
            Node::Merge(web_audio_api::node::ChannelMergerNode::new(base, p))
        }
        "iir" => {
            let p = IIRFilterOptions {
                audio_node_options: node_options(o, AudioNodeOptions::default()),
                feedforward: number_list(o.get("feedforward")),
                feedback: number_list(o.get("feedback")),
            };
            Node::Iir(web_audio_api::node::IIRFilterNode::new(base, p))
        }
        "streamDestination" => {
            let defaults = AudioNodeOptions {
                channel_count: 2,
                channel_count_mode: ChannelCountMode::Explicit,
                channel_interpretation: ChannelInterpretation::Speakers,
            };
            Node::StreamDest(MediaStreamAudioDestinationNode::new(base, node_options(o, defaults)))
        }
        "streamSource" => {
            // The stream is either another node's destination stream, or PCM
            // pushed by the host under a key (media elements, capture tracks).
            let stream: MediaStream = if let Some(from) = int(o, "fromNode") {
                match inner.nodes.get(&(from as u32)) {
                    Some(Node::StreamDest(destination)) => destination.stream().clone(),
                    _ => return Err(err("InvalidStateError", "the stream has no audio source")),
                }
            } else {
                let key = text(o, "feedKey").ok_or_else(|| err("InvalidStateError", "the stream has no audio source"))?;
                let feed = crate::feed(key);
                MediaStream::from_tracks(vec![MediaStreamTrack::from_iter(crate::FeedIter::new(feed))])
            };
            Node::StreamSrc(web_audio_api::node::MediaStreamAudioSourceNode::new(
                base,
                MediaStreamAudioSourceOptions { media_stream: &stream },
            ))
        }
        "scriptProcessor" => {
            let size = int(o, "bufferSize").unwrap_or(4096);
            let inputs = int(o, "numberOfInputChannels").unwrap_or(2);
            let outputs = int(o, "numberOfOutputChannels").unwrap_or(2);
            let node = base.create_script_processor(size, inputs, outputs);
            let scripts = ctx.scripts.clone();
            let events = ctx.events.clone();
            let counter = ctx.script_token.clone();
            node.set_onaudioprocess(move |event| {
                let token = counter.fetch_add(1, Ordering::Relaxed);
                let note = json!({
                    "type": "audioprocess",
                    "node": id,
                    "token": token,
                    "rate": event.input_buffer.sample_rate(),
                    "inputChannels": event.input_buffer.number_of_channels(),
                    "outputChannels": event.output_buffer.number_of_channels(),
                    "length": event.input_buffer.length(),
                    "playbackTime": event.playback_time,
                });
                let mut pending = scripts.lock();
                // A page that stops answering must not grow the table without
                // bound; dropping the oldest event sends it back as silence.
                while pending.len() >= 16 {
                    let Some(oldest) = pending.keys().min().copied() else { break };
                    pending.remove(&oldest);
                }
                pending.insert(token, event);
                drop(pending);
                push_event(&events, note);
            });
            Node::Script(node)
        }
        "worklet" => {
            let name = text(o, "name").ok_or_else(|| err("TypeError", "AudioWorkletNode needs a processor name"))?;
            let descriptors = ctx
                .queue
                .descriptors
                .lock()
                .get(name)
                .cloned()
                .ok_or_else(|| err("InvalidStateError", "the processor name is not registered"))?;
            set_pending_descriptors(descriptors);
            let shared = Arc::new(NodeShared::new(id, ctx.queue.clone()));
            let mut parameter_data = HashMap::new();
            if let Some(map) = o.get("parameterData").and_then(Value::as_object) {
                for (key, value) in map {
                    if let Some(v) = value.as_f64() {
                        parameter_data.insert(key.clone(), v);
                    }
                }
            }
            let number_of_inputs = int(o, "numberOfInputs").unwrap_or(1);
            let number_of_outputs = int(o, "numberOfOutputs").unwrap_or(1);
            let output_channel_count: Vec<usize> =
                number_list(o.get("outputChannelCount")).into_iter().map(|v| v as usize).collect();
            let node = AudioWorkletNode::new::<JsProcessor>(
                base,
                AudioWorkletNodeOptions {
                    number_of_inputs,
                    number_of_outputs,
                    output_channel_count,
                    parameter_data,
                    processor_options: ProcessorOptions(shared.clone()),
                    audio_node_options: node_options(o, AudioNodeOptions::default()),
                },
            );
            inner.shared.insert(id, shared);
            let options = json!({
                "processorOptions": o.get("processorOptions").cloned().unwrap_or(Value::Null),
                "numberOfInputs": number_of_inputs,
                "numberOfOutputs": number_of_outputs,
                "outputChannelCount": o.get("outputChannelCount").cloned().unwrap_or(Value::Null),
            })
            .to_string();
            ctx.queue.push(Msg::Construct { node: id, name: name.to_owned(), options });
            Node::Worklet(node)
        }
        // The concrete context has a private method of the same name, so the
        // trait method is called explicitly.
        "listener" => Node::Listener(BaseAudioContext::listener(base)),
        other => return Err(err("NotSupportedError", format!("unknown node kind {other}"))),
    })
}

pub(crate) fn periodic_wave(base: &ConcreteBaseAudioContext, o: &Value) -> Result<PeriodicWave, WaError> {
    let list = |key: &str| -> Option<Vec<f32>> {
        o.get(key)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_f64).map(|v| v as f32).collect())
    };
    Ok(base.create_periodic_wave(PeriodicWaveOptions {
        real: list("real"),
        imag: list("imag"),
        disable_normalization: flag(o, "disableNormalization").unwrap_or(false),
    }))
}

fn oscillator_type(name: &str) -> Result<OscillatorType, WaError> {
    Ok(match name {
        "sine" => OscillatorType::Sine,
        "square" => OscillatorType::Square,
        "sawtooth" => OscillatorType::Sawtooth,
        "triangle" => OscillatorType::Triangle,
        "custom" => return Err(err("InvalidStateError", "custom is set with setPeriodicWave")),
        other => return Err(err("TypeError", format!("invalid oscillator type {other}"))),
    })
}

fn biquad_type(name: &str) -> Result<BiquadFilterType, WaError> {
    Ok(match name {
        "lowpass" => BiquadFilterType::Lowpass,
        "highpass" => BiquadFilterType::Highpass,
        "bandpass" => BiquadFilterType::Bandpass,
        "notch" => BiquadFilterType::Notch,
        "allpass" => BiquadFilterType::Allpass,
        "peaking" => BiquadFilterType::Peaking,
        "lowshelf" => BiquadFilterType::Lowshelf,
        "highshelf" => BiquadFilterType::Highshelf,
        other => return Err(err("TypeError", format!("invalid filter type {other}"))),
    })
}

fn oversample(name: &str) -> Result<OverSampleType, WaError> {
    Ok(match name {
        "none" => OverSampleType::None,
        "2x" => OverSampleType::X2,
        "4x" => OverSampleType::X4,
        other => return Err(err("TypeError", format!("invalid oversample {other}"))),
    })
}

fn panning_model(name: &str) -> Result<PanningModelType, WaError> {
    Ok(match name {
        "equalpower" => PanningModelType::EqualPower,
        "HRTF" => PanningModelType::HRTF,
        other => return Err(err("TypeError", format!("invalid panning model {other}"))),
    })
}

fn distance_model(name: &str) -> Result<DistanceModelType, WaError> {
    Ok(match name {
        "linear" => DistanceModelType::Linear,
        "inverse" => DistanceModelType::Inverse,
        "exponential" => DistanceModelType::Exponential,
        other => return Err(err("TypeError", format!("invalid distance model {other}"))),
    })
}

/// Sets one property on a node.
pub(crate) fn set_property(
    node: &mut Node,
    waves: &HashMap<u32, PeriodicWave>,
    prop: &str,
    v: &Value,
    bytes: &[u8],
) -> Result<(), WaError> {
    // Properties every AudioNode has.
    if let Some(any) = node.as_node() {
        match prop {
            "channelCount" => {
                any.set_channel_count(v.as_u64().unwrap_or(2) as usize);
                return Ok(());
            }
            "channelCountMode" => {
                any.set_channel_count_mode(match v.as_str() {
                    Some("max") => ChannelCountMode::Max,
                    Some("clamped-max") => ChannelCountMode::ClampedMax,
                    Some("explicit") => ChannelCountMode::Explicit,
                    _ => return Err(err("TypeError", "invalid channelCountMode")),
                });
                return Ok(());
            }
            "channelInterpretation" => {
                any.set_channel_interpretation(match v.as_str() {
                    Some("speakers") => ChannelInterpretation::Speakers,
                    Some("discrete") => ChannelInterpretation::Discrete,
                    _ => return Err(err("TypeError", "invalid channelInterpretation")),
                });
                return Ok(());
            }
            _ => {}
        }
    }
    let number = v.as_f64().unwrap_or(0.0);
    let text_value = v.as_str().unwrap_or("");
    match (node, prop) {
        (Node::Osc(n), "type") => n.set_type(oscillator_type(text_value)?),
        (Node::Osc(n), "periodicWave") => {
            let wave = waves
                .get(&(number as u32))
                .ok_or_else(|| err("InvalidStateError", "unknown PeriodicWave"))?;
            n.set_periodic_wave(wave.clone());
        }
        (Node::Biquad(n), "type") => n.set_type(biquad_type(text_value)?),
        (Node::Shaper(n), "curve") => {
            let curve = floats(bytes);
            if curve.len() < 2 {
                return Err(err("InvalidStateError", "the curve needs at least two points"));
            }
            n.set_curve(curve);
        }
        (Node::Shaper(n), "oversample") => n.set_oversample(oversample(text_value)?),
        (Node::Conv(n), "buffer") => {
            if v.is_object() {
                n.set_buffer(buffer_from(v, bytes)?);
            } else {
                n.clear_buffer();
            }
        }
        (Node::Conv(n), "normalize") => n.set_normalize(v.as_bool().unwrap_or(true)),
        (Node::BufSrc(n), "buffer") => {
            if v.is_object() {
                n.set_buffer(buffer_from(v, bytes)?);
            } else {
                n.clear_buffer();
            }
        }
        (Node::BufSrc(n), "loop") => n.set_loop(v.as_bool().unwrap_or(false)),
        (Node::BufSrc(n), "loopStart") => n.set_loop_start(number),
        (Node::BufSrc(n), "loopEnd") => n.set_loop_end(number),
        (Node::Analyser(n), "fftSize") => n.set_fft_size(number as usize),
        (Node::Analyser(n), "minDecibels") => n.set_min_decibels(number),
        (Node::Analyser(n), "maxDecibels") => n.set_max_decibels(number),
        (Node::Analyser(n), "smoothingTimeConstant") => n.set_smoothing_time_constant(number),
        (Node::Panner(n), "panningModel") => n.set_panning_model(panning_model(text_value)?),
        (Node::Panner(n), "distanceModel") => n.set_distance_model(distance_model(text_value)?),
        (Node::Panner(n), "refDistance") => n.set_ref_distance(number),
        (Node::Panner(n), "maxDistance") => n.set_max_distance(number),
        (Node::Panner(n), "rolloffFactor") => n.set_rolloff_factor(number),
        (Node::Panner(n), "coneInnerAngle") => n.set_cone_inner_angle(number),
        (Node::Panner(n), "coneOuterAngle") => n.set_cone_outer_angle(number),
        (Node::Panner(n), "coneOuterGain") => n.set_cone_outer_gain(number),
        (_, other) => return Err(err("NotSupportedError", format!("cannot set {other} on this node"))),
    }
    Ok(())
}

/// Starts or stops a scheduled source.
pub(crate) fn start_stop(node: &mut Node, start: bool, o: &Value) -> Result<(), WaError> {
    let when = num(o, "when").unwrap_or(0.0);
    let offset = num(o, "offset");
    let duration = num(o, "duration");
    match node {
        Node::Osc(n) => {
            if start {
                n.start_at(when);
            } else {
                n.stop_at(when);
            }
        }
        Node::Const(n) => {
            if start {
                n.start_at(when);
            } else {
                n.stop_at(when);
            }
        }
        Node::BufSrc(n) => {
            if !start {
                n.stop_at(when);
            } else if let Some(duration) = duration {
                n.start_at_with_offset_and_duration(when, offset.unwrap_or(0.0), duration);
            } else if let Some(offset) = offset {
                n.start_at_with_offset(when, offset);
            } else {
                n.start_at(when);
            }
        }
        _ => return Err(err("InvalidStateError", "this node cannot be started")),
    }
    Ok(())
}
