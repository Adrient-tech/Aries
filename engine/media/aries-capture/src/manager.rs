//! getUserMedia / getDisplayMedia orchestration: permission, device choice, open.

use crate::devices::{DeviceKind, find_device};
use crate::permission::{PermissionKind, request_permissions};
use crate::track::{MediaKind, Track, find_live_local};
use std::sync::Arc;

/// Errors map one-to-one to the DOMException names the web platform defines.
#[derive(Debug, Clone)]
pub enum CaptureError {
    /// `NotAllowedError`
    NotAllowed(String),
    /// `NotFoundError`
    NotFound(String),
    /// `NotReadableError`
    NotReadable(String),
    /// `OverconstrainedError`; the string is the constraint name.
    Overconstrained(String),
    /// `TypeError`
    Type(String),
    /// `NotSupportedError`
    NotSupported(String),
}

impl CaptureError {
    pub fn dom_name(&self) -> &'static str {
        match self {
            Self::NotAllowed(_) => "NotAllowedError",
            Self::NotFound(_) => "NotFoundError",
            Self::NotReadable(_) => "NotReadableError",
            Self::Overconstrained(_) => "OverconstrainedError",
            Self::Type(_) => "TypeError",
            Self::NotSupported(_) => "NotSupportedError",
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Self::NotAllowed(m)
            | Self::NotFound(m)
            | Self::NotReadable(m)
            | Self::Overconstrained(m)
            | Self::Type(m)
            | Self::NotSupported(m) => m,
        }
    }
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.dom_name(), self.message())
    }
}

impl std::error::Error for CaptureError {}

#[derive(Clone, Debug, Default)]
pub struct VideoConstraints {
    /// `deviceId` (exact or ideal; both are treated as a request).
    pub device_id: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<u32>,
    /// `{exact: n}` constraints: opening fails with `OverconstrainedError`
    /// when the device cannot deliver exactly this.
    pub exact_width: bool,
    pub exact_height: bool,
    pub exact_frame_rate: bool,
}

#[derive(Clone, Debug, Default)]
pub struct AudioConstraints {
    pub device_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct UserMediaRequest {
    /// Serialized origin of the requesting document.
    pub origin: String,
    pub audio: Option<AudioConstraints>,
    pub video: Option<VideoConstraints>,
}

#[derive(Clone, Debug, Default)]
pub struct DisplayMediaRequest {
    pub origin: String,
    pub video: bool,
    pub audio: bool,
}

/// Blocking: may show a permission prompt and open hardware. Call from a worker thread.
pub fn get_user_media(request: &UserMediaRequest) -> Result<Vec<Arc<Track>>, CaptureError> {
    if request.audio.is_none() && request.video.is_none() {
        return Err(CaptureError::Type(
            "At least one of audio and video must be requested".into(),
        ));
    }
    // Resolve devices first so a missing device fails before any prompt.
    let camera = match &request.video {
        Some(video) => Some(
            find_device(DeviceKind::VideoInput, video.device_id.as_deref()).ok_or_else(|| {
                match video.device_id {
                    Some(_) => CaptureError::Overconstrained("deviceId".into()),
                    None => CaptureError::NotFound("Requested device not found".into()),
                }
            })?,
        ),
        None => None,
    };
    let microphone = match &request.audio {
        Some(audio) => Some(
            find_device(DeviceKind::AudioInput, audio.device_id.as_deref()).ok_or_else(|| {
                match audio.device_id {
                    Some(_) => CaptureError::Overconstrained("deviceId".into()),
                    None => CaptureError::NotFound("Requested device not found".into()),
                }
            })?,
        ),
        None => None,
    };
    let mut kinds = Vec::new();
    if camera.is_some() {
        kinds.push(PermissionKind::Camera);
    }
    if microphone.is_some() {
        kinds.push(PermissionKind::Microphone);
    }
    if !request_permissions(&request.origin, &kinds) {
        return Err(CaptureError::NotAllowed("Permission denied".into()));
    }

    let mut tracks: Vec<Arc<Track>> = Vec::new();
    if let (Some(device), Some(constraints)) = (camera, &request.video) {
        match open_camera(&device.native, &device.label, &device.device_id, constraints) {
            Ok(track) => tracks.push(track),
            Err(error) => return Err(error),
        }
    }
    if let (Some(device), Some(constraints)) = (microphone, &request.audio) {
        match open_microphone(&device.native, &device.label, &device.device_id, constraints) {
            Ok(track) => tracks.push(track),
            Err(error) => {
                for track in &tracks {
                    track.stop();
                }
                return Err(error);
            }
        }
    }
    Ok(tracks)
}

#[cfg(feature = "camera")]
fn open_camera(
    native: &str,
    label: &str,
    device_id: &str,
    constraints: &VideoConstraints,
) -> Result<Arc<Track>, CaptureError> {
    // A camera is single-user at the driver level: later requests for the same
    // device share the running source through a clone.
    if let Some(live) = find_live_local(MediaKind::Video, device_id) {
        return Ok(live.clone_track());
    }
    crate::camera::open(native, label, device_id, constraints)
}

#[cfg(not(feature = "camera"))]
fn open_camera(_: &str, _: &str, _: &str, _: &VideoConstraints) -> Result<Arc<Track>, CaptureError> {
    Err(CaptureError::NotSupported("built without camera support".into()))
}

#[cfg(feature = "microphone")]
fn open_microphone(
    native: &str,
    label: &str,
    device_id: &str,
    constraints: &AudioConstraints,
) -> Result<Arc<Track>, CaptureError> {
    if let Some(live) = find_live_local(MediaKind::Audio, device_id) {
        return Ok(live.clone_track());
    }
    crate::microphone::open(Some(native), label, device_id, constraints)
}

#[cfg(not(feature = "microphone"))]
fn open_microphone(_: &str, _: &str, _: &str, _: &AudioConstraints) -> Result<Arc<Track>, CaptureError> {
    Err(CaptureError::NotSupported("built without microphone support".into()))
}

/// Blocking: asks permission, then the desktop portal shows its own picker.
///
/// With `audio: true` the system sound is captured when the sound server
/// exposes a "monitor" input (PulseAudio and PipeWire-pulse do); permission
/// for it is part of the screen-share grant. When no monitor input exists the
/// result holds only the video track, which the web platform allows.
pub fn get_display_media(request: &DisplayMediaRequest) -> Result<Vec<Arc<Track>>, CaptureError> {
    if !request.video {
        return Err(CaptureError::Type("getDisplayMedia requires video".into()));
    }
    if !request_permissions(&request.origin, &[PermissionKind::Screen]) {
        return Err(CaptureError::NotAllowed("Permission denied".into()));
    }
    let mut tracks = vec![crate::screen::open()?];
    if request.audio {
        #[cfg(feature = "microphone")]
        {
            if let Some(monitor) = crate::devices::find_monitor_input()
                && let Ok(audio) = crate::microphone::open(
                    Some(&monitor.native),
                    "System audio",
                    &monitor.device_id,
                    &AudioConstraints::default(),
                )
            {
                tracks.push(audio);
            }
        }
    }
    Ok(tracks)
}
