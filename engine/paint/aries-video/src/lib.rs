#![cfg(all(
    feature = "media-ext",
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]

//! Audio and video playback for Aries: FFmpeg demuxing and decoding
//! (software, or VA-API hardware decoding on Linux) and speaker output.

mod audio;
pub mod codecs_api;
mod container;
mod demux;
pub mod encoder;
mod fragmented;
mod gpu_surface;
pub mod ranged;
pub mod mpris;
pub mod recorder;
#[cfg(target_os = "linux")]
mod remote_media;
/// Out-of-process media decoding is Linux only (the helper sandbox is Linux only).
#[cfg(not(target_os = "linux"))]
mod remote_media {
    pub fn install_remote_media_if_enabled() {}
    pub(crate) fn remote_sender() -> Option<std::sync::mpsc::Sender<crate::worker::Command>> {
        None
    }
    pub(crate) fn spawn_dedicated() -> Option<std::sync::mpsc::Sender<crate::worker::Command>> {
        None
    }
}
mod video_decoder;
mod worker;

pub use audio::{AudioCaptureSink, AudioPlayback};
pub use demux::{MediaFile, VideoMetadata, hardware_video_codecs};
pub use video_decoder::{HW_AV1, HW_H264, HW_HEVC, HW_VP8, HW_VP9};
pub use fragmented::FragmentAppend;
pub use ranged::{RangedResource, parse_content_range};
pub use aries_gpu_layer::VideoSurface;
pub use video_decoder::{GPU_QUEUE_FRAMES, OutputLimit, VideoFrame};
pub use remote_media::install_remote_media_if_enabled;
#[cfg(target_os = "linux")]
pub use remote_media::run_media_helper;
pub use worker::{DecodeRequest, DecodeResult, VideoWorker};
