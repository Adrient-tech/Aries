//! Speaker output for audio tracks (`<audio srcObject>`, `<video srcObject>`,
//! remote WebRTC audio). Uses the default output device through cpal.

use crate::manager::CaptureError;
use crate::track::{AudioChunk, Track};
use cpal::SampleFormat;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// About half a second of audio; older samples are dropped when playback lags.
const MAX_BUFFER_SECONDS: f64 = 0.5;

struct Playback {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    gain_bits: Arc<AtomicU32>,
}

fn playbacks() -> &'static Mutex<HashMap<u64, Playback>> {
    static PLAYBACKS: OnceLock<Mutex<HashMap<u64, Playback>>> = OnceLock::new();
    PLAYBACKS.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_PLAYBACK: AtomicU64 = AtomicU64::new(1);

/// Starts playing `track` and returns a playback id. The sound stops with
/// [`stop_playback`] or when the track ends.
pub fn start_playback(track: &Arc<Track>) -> Result<u64, CaptureError> {
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let gain_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), CaptureError>>();
    let chunks = track.subscribe_audio();
    let source = Arc::clone(track);
    let (stop_t, paused_t, gain_t) = (Arc::clone(&stop), Arc::clone(&paused), Arc::clone(&gain_bits));

    // The cpal stream is not Send: it lives on this thread.
    std::thread::Builder::new()
        .name("aries-speaker".into())
        .spawn(move || {
            let host = cpal::default_host();
            let Some(device) = host.default_output_device() else {
                let _ = ready_tx.send(Err(CaptureError::NotFound("audio output device".into())));
                return;
            };
            let supported = match device.default_output_config() {
                Ok(config) => config,
                Err(error) => {
                    let _ = ready_tx.send(Err(CaptureError::NotReadable(error.to_string())));
                    return;
                }
            };
            let out_rate = supported.sample_rate().0;
            let out_channels = supported.channels() as usize;
            let config = supported.config();
            let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
            let fill = {
                let (ring, gain, paused) = (Arc::clone(&ring), Arc::clone(&gain_t), Arc::clone(&paused_t));
                move |out: &mut [f32]| {
                    let gain = f32::from_bits(gain.load(Ordering::Relaxed));
                    let silent = paused.load(Ordering::Relaxed);
                    let mut ring = ring.lock();
                    for sample in out.iter_mut() {
                        let value = ring.pop_front().unwrap_or(0.0);
                        *sample = if silent { 0.0 } else { value * gain };
                    }
                }
            };
            let on_error = |error: cpal::StreamError| eprintln!("aries-capture: speaker: {error}");
            let built = match supported.sample_format() {
                SampleFormat::F32 => {
                    let mut fill = fill.clone();
                    device.build_output_stream(&config, move |out: &mut [f32], _| fill(out), on_error, None)
                }
                SampleFormat::I16 => {
                    let mut fill = fill.clone();
                    let mut scratch: Vec<f32> = Vec::new();
                    device.build_output_stream(
                        &config,
                        move |out: &mut [i16], _| {
                            scratch.resize(out.len(), 0.0);
                            fill(&mut scratch);
                            for (dst, src) in out.iter_mut().zip(&scratch) {
                                *dst = (src.clamp(-1.0, 1.0) * 32767.0) as i16;
                            }
                        },
                        on_error,
                        None,
                    )
                }
                SampleFormat::U16 => {
                    let mut fill = fill.clone();
                    let mut scratch: Vec<f32> = Vec::new();
                    device.build_output_stream(
                        &config,
                        move |out: &mut [u16], _| {
                            scratch.resize(out.len(), 0.0);
                            fill(&mut scratch);
                            for (dst, src) in out.iter_mut().zip(&scratch) {
                                *dst = ((src.clamp(-1.0, 1.0) * 32767.0) + 32768.0) as u16;
                            }
                        },
                        on_error,
                        None,
                    )
                }
                other => {
                    let _ = ready_tx.send(Err(CaptureError::NotReadable(format!(
                        "unsupported output sample format {other:?}"
                    ))));
                    return;
                }
            };
            let stream = match built {
                Ok(stream) => stream,
                Err(error) => {
                    let _ = ready_tx.send(Err(CaptureError::NotReadable(error.to_string())));
                    return;
                }
            };
            if let Err(error) = stream.play() {
                let _ = ready_tx.send(Err(CaptureError::NotReadable(error.to_string())));
                return;
            }
            let _ = ready_tx.send(Ok(()));

            let max_samples = (f64::from(out_rate) * out_channels as f64 * MAX_BUFFER_SECONDS) as usize;
            let mut phase = 0.0f64;
            let mut last_frame: Vec<f32> = vec![0.0; out_channels];
            while !stop_t.load(Ordering::Acquire) && !source.is_ended() {
                let Ok(chunk) = chunks.recv_timeout(Duration::from_millis(50)) else {
                    continue;
                };
                let chunk = source.chunk_for_sender(chunk);
                let converted = convert(&chunk, out_rate, out_channels, &mut phase, &mut last_frame);
                let mut ring = ring.lock();
                ring.extend(converted);
                while ring.len() > max_samples {
                    ring.pop_front();
                }
            }
            drop(stream);
        })
        .map_err(|error| CaptureError::NotReadable(error.to_string()))?;

    ready_rx
        .recv()
        .map_err(|_| CaptureError::NotReadable("speaker thread ended".into()))??;
    let id = NEXT_PLAYBACK.fetch_add(1, Ordering::Relaxed);
    playbacks().lock().insert(id, Playback { stop, paused, gain_bits });
    Ok(id)
}

/// Linear resample to the device rate and map channels (extra input channels
/// are dropped, missing ones repeat the last).
fn convert(
    chunk: &AudioChunk,
    out_rate: u32,
    out_channels: usize,
    phase: &mut f64,
    last_frame: &mut Vec<f32>,
) -> Vec<f32> {
    let in_channels = chunk.channels.max(1) as usize;
    let frames = chunk.samples.len() / in_channels;
    if frames == 0 || chunk.sample_rate == 0 {
        return Vec::new();
    }
    let step = f64::from(chunk.sample_rate) / f64::from(out_rate);
    let sample_at = |frame: isize, channel: usize, last: &Vec<f32>| -> f32 {
        if frame < 0 {
            last[channel]
        } else {
            chunk.samples[frame as usize * in_channels + channel.min(in_channels - 1)]
        }
    };
    let mut out = Vec::with_capacity((frames as f64 / step) as usize * out_channels + out_channels);
    while *phase < frames as f64 {
        let index = phase.floor();
        let frac = (*phase - index) as f32;
        let a = index as isize;
        let b = (a + 1).min(frames as isize - 1);
        for channel in 0..out_channels {
            let low = sample_at(a, channel, last_frame);
            let high = sample_at(b, channel, last_frame);
            out.push(low + (high - low) * frac);
        }
        *phase += step;
    }
    *phase -= frames as f64;
    for channel in 0..out_channels {
        last_frame[channel] = chunk.samples[(frames - 1) * in_channels + channel.min(in_channels - 1)];
    }
    out
}

/// `volume` is 0.0 to 1.0. A paused playback outputs silence but keeps its place.
pub fn set_playback(id: u64, gain: f32, paused: bool) {
    if let Some(playback) = playbacks().lock().get(&id) {
        playback.gain_bits.store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        playback.paused.store(paused, Ordering::Relaxed);
    }
}

pub fn stop_playback(id: u64) {
    if let Some(playback) = playbacks().lock().remove(&id) {
        playback.stop.store(true, Ordering::Release);
    }
}
