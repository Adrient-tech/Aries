//! Aries media capture.
//!
//! Owns the process-wide registry of media tracks. A track is produced by a
//! capture source (camera, microphone, screen) or by a remote WebRTC peer
//! (`aries-webrtc`). Consumers read from it in two ways:
//!
//! * `<video srcObject>` painting: call [`Track::latest_video_frame`], which
//!   returns the newest `Arc<RgbaImage>` (the same image type
//!   `aries-video::VideoFrame` uses, so the existing video paint path can draw it).
//! * Encoders / speakers: call [`Track::subscribe_video`] / [`Track::subscribe_audio`].

mod devices;
mod events;
mod manager;
mod permission;
mod track;

#[cfg(all(feature = "camera", target_os = "linux"))]
mod camera;
#[cfg(all(feature = "microphone", target_os = "linux"))]
mod microphone;
mod screen;
#[cfg(all(feature = "microphone", target_os = "linux"))]
mod speaker;

pub use devices::{DeviceInfo, DeviceKind, enumerate_devices};
pub use events::{drain_events, has_pending_events, push_event, set_wake};
pub use manager::{
    AudioConstraints, CaptureError, DisplayMediaRequest, UserMediaRequest, VideoConstraints,
    get_display_media, get_user_media,
};
pub use permission::{PermissionKind, request_permission, request_permissions, set_permission_handler};
#[cfg(all(feature = "microphone", target_os = "linux"))]
pub use speaker::{set_playback, start_playback, stop_playback};
pub use track::{
    AudioChunk, MediaKind, Track, TrackId, VideoFrame, lookup_track, register_remote_track,
};
