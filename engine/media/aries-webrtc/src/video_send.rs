//! Video codecs Aries can send, and one sender type that hides which encoder is behind it.
//!
//! * H.264: OpenH264 (feature `h264`, see Cargo.toml for the patent note).
//! * VP8, VP9, AV1: libvpx and libaom through FFmpeg, when
//!   `scripts/build_ffmpeg.sh` built them in.
//!
//! The order in which codecs are offered for sending is the order of
//! [`send_codecs`]. `ARIES_WEBRTC_VIDEO_CODEC=vp8|vp9|av1|h264` moves one codec
//! to the front.

use crate::codec::VideoSendParameters;
use crate::ffmpeg_decode::VideoFormat;
use crate::ffmpeg_encode::{self, FfmpegEncoder};
use aries_image::RgbaImage;

const MAX_ENCODE_WIDTH: u32 = 1280;
/// A keyframe at least this often so late joiners and lossy links recover.
const KEYFRAME_EVERY: u32 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoSendCodec {
    H264,
    Vp8,
    Vp9,
    Av1,
}

impl VideoSendCodec {
    pub fn mime(self) -> &'static str {
        match self {
            Self::H264 => crate::media::MIME_H264,
            Self::Vp8 => crate::media::MIME_VP8,
            Self::Vp9 => crate::media::MIME_VP9,
            Self::Av1 => crate::media::MIME_AV1,
        }
    }

    fn format(self) -> Option<VideoFormat> {
        match self {
            Self::H264 => None,
            Self::Vp8 => Some(VideoFormat::Vp8),
            Self::Vp9 => Some(VideoFormat::Vp9),
            Self::Av1 => Some(VideoFormat::Av1),
        }
    }

    /// True when an encoder for this codec exists in this build.
    pub fn is_available(self) -> bool {
        match self.format() {
            Some(format) => ffmpeg_encode::is_available(format),
            None => cfg!(feature = "h264"),
        }
    }
}

/// Codecs this build can encode, in the order they are tried when binding a track.
pub fn send_codecs() -> Vec<VideoSendCodec> {
    let mut order = vec![VideoSendCodec::H264, VideoSendCodec::Vp8, VideoSendCodec::Vp9, VideoSendCodec::Av1];
    let preferred = match std::env::var("ARIES_WEBRTC_VIDEO_CODEC").as_deref() {
        Ok("h264") => Some(VideoSendCodec::H264),
        Ok("vp8") => Some(VideoSendCodec::Vp8),
        Ok("vp9") => Some(VideoSendCodec::Vp9),
        Ok("av1") => Some(VideoSendCodec::Av1),
        _ => None,
    };
    if let Some(preferred) = preferred {
        order.retain(|codec| *codec != preferred);
        order.insert(0, preferred);
    }
    order.retain(|codec| codec.is_available());
    order
}

/// Even output size within the encoding budget: `scale_down_by` first, then the width cap.
fn target_size(width: u32, height: u32, scale_down_by: f32) -> (u32, u32) {
    let mut scale = scale_down_by.max(1.0);
    if width as f32 / scale > MAX_ENCODE_WIDTH as f32 {
        scale = width as f32 / MAX_ENCODE_WIDTH as f32;
    }
    let even = |value: u32| (((value as f32 / scale) as u32) & !1).max(2);
    (even(width), even(height))
}

enum Inner {
    #[cfg(feature = "h264")]
    H264(crate::h264::VideoEncoder),
    Ffmpeg(Option<FfmpegEncoder>),
}

pub struct VideoSender {
    codec: VideoSendCodec,
    parameters: VideoSendParameters,
    frames: u32,
    keyframe_requested: bool,
    inner: Inner,
}

impl VideoSender {
    pub fn new(codec: VideoSendCodec, parameters: VideoSendParameters) -> Result<Self, String> {
        let inner = match codec {
            #[cfg(feature = "h264")]
            VideoSendCodec::H264 => Inner::H264(crate::h264::VideoEncoder::new(parameters)?),
            #[cfg(not(feature = "h264"))]
            VideoSendCodec::H264 => return Err("built without the h264 feature".into()),
            _ => Inner::Ffmpeg(None),
        };
        Ok(Self { codec, parameters, frames: 0, keyframe_requested: false, inner })
    }

    pub fn set_parameters(&mut self, parameters: VideoSendParameters) {
        let rebuild = parameters.max_bitrate_bps != self.parameters.max_bitrate_bps
            || parameters.max_framerate != self.parameters.max_framerate;
        self.parameters = parameters;
        match &mut self.inner {
            #[cfg(feature = "h264")]
            Inner::H264(encoder) => encoder.set_parameters(parameters),
            // Dropping the encoder makes the next frame build a new one with the new settings.
            Inner::Ffmpeg(encoder) => {
                if rebuild {
                    *encoder = None;
                }
            }
        }
    }

    pub fn request_keyframe(&mut self) {
        self.keyframe_requested = true;
        #[cfg(feature = "h264")]
        if let Inner::H264(encoder) = &mut self.inner {
            encoder.request_keyframe();
        }
    }

    /// Returns one encoded frame (an Annex-B access unit for H.264, a frame for VP8/VP9,
    /// a temporal unit for AV1), or None when the encoder produced nothing.
    pub fn encode(&mut self, image: &RgbaImage) -> Option<Vec<u8>> {
        match &mut self.inner {
            #[cfg(feature = "h264")]
            Inner::H264(encoder) => encoder.encode(image),
            Inner::Ffmpeg(slot) => {
                let format = self.codec.format()?;
                let (width, height) = target_size(image.width, image.height, self.parameters.scale_down_by);
                if slot.as_ref().is_none_or(|encoder| encoder.size() != (width, height)) {
                    let fps = self.parameters.max_framerate.unwrap_or(30.0);
                    let default_bitrate = (u64::from(width) * u64::from(height) * fps as u64 / 10).clamp(300_000, 6_000_000);
                    let bitrate = self.parameters.max_bitrate_bps.unwrap_or(default_bitrate as u32);
                    *slot = FfmpegEncoder::new(format, width, height, bitrate, fps).ok();
                    self.frames = 0;
                }
                let force_key = self.frames % KEYFRAME_EVERY == 0 || std::mem::take(&mut self.keyframe_requested);
                self.frames = self.frames.wrapping_add(1);
                slot.as_mut()?.encode(&image.rgba, image.width, image.height, force_key)
            }
        }
    }
}
