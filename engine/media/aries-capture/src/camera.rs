//! Camera capture through V4L2 (nokhwa).
//!
//! Formats are tried in order: YUYV, NV12, MJPEG. MJPEG frames are decoded
//! with `aries-image` (libjpeg-turbo), so no extra JPEG library is needed.

use crate::manager::{CaptureError, VideoConstraints};
use crate::track::{MediaKind, Track, register_local_track};
use aries_image::RgbaImage;
use nokhwa::Camera;
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// Frame errors in a row (20 ms apart) before the camera counts as unplugged.
const MAX_CONSECUTIVE_ERRORS: u32 = 100;

type Settings = (u32, u32, f32);

enum Command {
    Reconfigure(VideoConstraints, Sender<Result<Settings, CaptureError>>),
}

fn open_camera(index: u32, constraints: &VideoConstraints) -> Result<(Camera, Settings), CaptureError> {
    let width = constraints.width.unwrap_or(640);
    let height = constraints.height.unwrap_or(480);
    let fps = constraints.frame_rate.unwrap_or(30);
    let mut last_error = String::from("no usable video format");
    for frame_format in [FrameFormat::YUYV, FrameFormat::NV12, FrameFormat::MJPEG] {
        let requested = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(CameraFormat::new(
            Resolution::new(width, height),
            frame_format,
            fps,
        )));
        let mut camera = match Camera::new(CameraIndex::Index(index), requested) {
            Ok(camera) => camera,
            Err(error) => {
                last_error = error.to_string();
                continue;
            }
        };
        if let Err(error) = camera.open_stream() {
            last_error = error.to_string();
            continue;
        }
        let actual = camera.camera_format();
        let settings = (
            actual.resolution().width(),
            actual.resolution().height(),
            actual.frame_rate() as f32,
        );
        check_exact(constraints, settings)?;
        return Ok((camera, settings));
    }
    Err(CaptureError::NotReadable(last_error))
}

/// `exact` constraints must match what the device really delivers.
fn check_exact(constraints: &VideoConstraints, (width, height, fps): Settings) -> Result<(), CaptureError> {
    if constraints.exact_width && constraints.width.is_some_and(|w| w != width) {
        return Err(CaptureError::Overconstrained("width".into()));
    }
    if constraints.exact_height && constraints.height.is_some_and(|h| h != height) {
        return Err(CaptureError::Overconstrained("height".into()));
    }
    if constraints.exact_frame_rate && constraints.frame_rate.is_some_and(|f| (f as f32 - fps).abs() > 0.5) {
        return Err(CaptureError::Overconstrained("frameRate".into()));
    }
    Ok(())
}

fn grab(camera: &mut Camera) -> Option<RgbaImage> {
    let buffer = camera.frame().ok()?;
    if buffer.source_frame_format() == FrameFormat::MJPEG {
        return aries_image::decode_jpeg(buffer.buffer()).ok();
    }
    let image = buffer.decode_image::<RgbAFormat>().ok()?;
    let (width, height) = (image.width(), image.height());
    Some(RgbaImage { width, height, rgba: image.into_raw() })
}

pub(crate) fn open(
    native_index: &str,
    label: &str,
    device_id: &str,
    constraints: &VideoConstraints,
) -> Result<Arc<Track>, CaptureError> {
    let index: u32 = native_index
        .parse()
        .map_err(|_| CaptureError::NotFound("camera index".into()))?;
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = channel::<Result<Settings, CaptureError>>();
    let (track_tx, track_rx) = channel::<Arc<Track>>();
    let (command_tx, command_rx) = channel::<Command>();
    let initial = constraints.clone();
    let stop_for_thread = Arc::clone(&stop);

    // The camera lives on its own thread (nokhwa cameras are not Send on every backend).
    std::thread::Builder::new()
        .name("aries-camera".into())
        .spawn(move || {
            let (mut camera, settings) = match open_camera(index, &initial) {
                Ok(opened) => opened,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(settings));
            let Ok(track) = track_rx.recv() else { return };
            let track: Weak<Track> = Arc::downgrade(&track);
            capture_loop(index, &mut camera, &track, &stop_for_thread, &command_rx);
            let _ = camera.stop_stream();
        })
        .map_err(|error| CaptureError::NotReadable(error.to_string()))?;

    let settings = ready_rx
        .recv()
        .map_err(|_| CaptureError::NotReadable("camera thread ended".into()))??;
    let stop_flag = Arc::clone(&stop);
    let track = register_local_track(MediaKind::Video, label, device_id, move || {
        stop_flag.store(true, Ordering::Release);
    });
    track.set_settings(settings.0, settings.1, settings.2);
    // Re-open with new constraints on the capture thread and wait for the outcome.
    let commands = Mutex::new(command_tx);
    track.set_reconfigurer(move |constraints| {
        let (ack_tx, ack_rx) = channel();
        commands
            .lock()
            .send(Command::Reconfigure(constraints.clone(), ack_tx))
            .map_err(|_| CaptureError::NotReadable("camera thread ended".into()))?;
        ack_rx
            .recv_timeout(Duration::from_secs(8))
            .map_err(|_| CaptureError::NotReadable("camera did not reopen in time".into()))?
    });
    let _ = track_tx.send(Arc::clone(&track));
    Ok(track)
}

fn capture_loop(
    index: u32,
    camera: &mut Camera,
    track: &Weak<Track>,
    stop: &AtomicBool,
    commands: &Receiver<Command>,
) {
    let mut errors = 0u32;
    let mut settings: Settings = {
        let actual = camera.camera_format();
        (actual.resolution().width(), actual.resolution().height(), actual.frame_rate() as f32)
    };
    while !stop.load(Ordering::Acquire) {
        if let Ok(Command::Reconfigure(constraints, ack)) = commands.try_recv() {
            // Keep the running camera when the new one cannot be opened or is overconstrained.
            let _ = camera.stop_stream();
            match open_camera(index, &constraints) {
                Ok((new_camera, new_settings)) => {
                    *camera = new_camera;
                    settings = new_settings;
                    let _ = ack.send(Ok(new_settings));
                }
                Err(error) => {
                    let _ = camera.open_stream();
                    let _ = ack.send(Err(error));
                }
            }
        }
        let Some(image) = grab(camera) else {
            errors += 1;
            if errors >= MAX_CONSECUTIVE_ERRORS {
                if let Some(track) = track.upgrade() {
                    track.end_from_source();
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        errors = 0;
        let Some(track) = track.upgrade() else { return };
        if track.is_ended() {
            return;
        }
        track.set_settings(image.width, image.height, settings.2);
        track.push_video(Arc::new(image));
    }
}
