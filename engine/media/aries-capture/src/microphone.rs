//! Microphone capture through cpal.

use crate::manager::{AudioConstraints, CaptureError};
use crate::track::{AudioChunk, MediaKind, Track, register_local_track};
use cpal::SampleFormat;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) fn open(
    native_name: Option<&str>,
    label: &str,
    device_id: &str,
    _constraints: &AudioConstraints,
) -> Result<Arc<Track>, CaptureError> {
    let native_name = native_name.map(str::to_owned);
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), CaptureError>>();
    let (track_tx, track_rx) = std::sync::mpsc::channel::<Arc<Track>>();
    let stop_for_thread = Arc::clone(&stop);

    // cpal streams are not Send: build and keep the stream on this thread.
    std::thread::Builder::new()
        .name("aries-microphone".into())
        .spawn(move || {
            let host = cpal::default_host();
            let device = match &native_name {
                Some(name) => host
                    .input_devices()
                    .ok()
                    .and_then(|mut all| all.find(|d| d.name().is_ok_and(|n| &n == name))),
                None => host.default_input_device(),
            };
            let Some(device) = device else {
                let _ = ready_tx.send(Err(CaptureError::NotFound("microphone".into())));
                return;
            };
            let supported = match device.default_input_config() {
                Ok(config) => config,
                Err(error) => {
                    let _ = ready_tx.send(Err(CaptureError::NotReadable(error.to_string())));
                    return;
                }
            };
            let sample_rate = supported.sample_rate().0;
            let channels = supported.channels();
            let config = supported.config();
            // Filled once the caller has created the track.
            let slot: Arc<parking_lot::Mutex<Option<std::sync::Weak<Track>>>> =
                Arc::new(parking_lot::Mutex::new(None));
            let sink = {
                let slot = Arc::clone(&slot);
                move |samples: Vec<f32>| {
                    let weak = slot.lock().clone();
                    if let Some(track) = weak.and_then(|weak| weak.upgrade()) {
                        track.push_audio(AudioChunk {
                            sample_rate,
                            channels,
                            samples: Arc::new(samples),
                        });
                    }
                }
            };
            // A stream error (device unplugged) ends the track and the page sees `ended`.
            let on_error = {
                let slot = Arc::clone(&slot);
                move |error: cpal::StreamError| {
                    eprintln!("aries-capture: microphone: {error}");
                    let weak = slot.lock().clone();
                    if let Some(track) = weak.and_then(|weak| weak.upgrade()) {
                        track.end_from_source();
                    }
                }
            };
            let built = match supported.sample_format() {
                SampleFormat::F32 => {
                    let sink = sink.clone();
                    device.build_input_stream(&config, move |data: &[f32], _| sink(data.to_vec()), on_error.clone(), None)
                }
                SampleFormat::I16 => {
                    let sink = sink.clone();
                    device.build_input_stream(
                        &config,
                        move |data: &[i16], _| sink(data.iter().map(|s| f32::from(*s) / 32768.0).collect()),
                        on_error.clone(),
                        None,
                    )
                }
                SampleFormat::U16 => {
                    let sink = sink.clone();
                    device.build_input_stream(
                        &config,
                        move |data: &[u16], _| {
                            sink(data.iter().map(|s| (f32::from(*s) - 32768.0) / 32768.0).collect())
                        },
                        on_error.clone(),
                        None,
                    )
                }
                other => {
                    let _ = ready_tx.send(Err(CaptureError::NotReadable(format!(
                        "unsupported sample format {other:?}"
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
            if let Ok(track) = track_rx.recv() {
                *slot.lock() = Some(Arc::downgrade(&track));
            }
            while !stop_for_thread.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            drop(stream);
        })
        .map_err(|error| CaptureError::NotReadable(error.to_string()))?;

    ready_rx
        .recv()
        .map_err(|_| CaptureError::NotReadable("microphone thread ended".into()))??;
    let stop_flag = Arc::clone(&stop);
    let track = register_local_track(MediaKind::Audio, label, device_id, move || {
        stop_flag.store(true, Ordering::Release);
    });
    let _ = track_tx.send(Arc::clone(&track));
    Ok(track)
}
