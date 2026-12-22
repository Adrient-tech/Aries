//! `MediaRecorder` back end: encodes RGBA pictures and interleaved f32 sound
//! (what `canvas.captureStream()` and microphone/camera `MediaStream`s give the
//! renderer) and muxes them into a streaming WebM or fragmented MP4.
//!
//! The container is written to memory through a custom FFmpeg output, so the
//! caller can hand out `dataavailable` blobs at any time with `take_data()`.
//! WebM is written in live mode and MP4 as fragments, so every blob is a valid
//! continuation of the last (the same shape Chrome produces).
//!
//! Needs the encoders and muxers listed in encoder.rs / the W7 report; with a
//! build that lacks them `is_type_supported` is false and `Recorder::new` fails
//! with a clear error.

use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow, bail, ensure};
use rsmpeg::avcodec::AVPacket;
use rsmpeg::avformat::{AVFormatContextOutput, AVIOContextContainer, AVIOContextCustom};
use rsmpeg::avutil::{AVDictionary, AVMem};
use rsmpeg::ffi;

use crate::codecs_api::{AudioCodec, VideoCodec};
use crate::demux::quiet_ffmpeg_logs;
use crate::encoder::{RawAudioEncoder, RawVideoEncoder};
use crate::video_decoder::MICROSECONDS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Container {
    WebM,
    Mp4,
}

impl Container {
    fn muxer(self) -> &'static std::ffi::CStr {
        match self {
            Self::WebM => c"webm",
            Self::Mp4 => c"mp4",
        }
    }
}

/// The codecs and container a recording will use.
#[derive(Clone, Debug)]
struct Plan {
    container: Container,
    video: Option<VideoCodec>,
    audio: Option<AudioCodec>,
    mime: String,
}

fn codec_label(video: Option<VideoCodec>, audio: Option<AudioCodec>) -> String {
    let mut labels = Vec::new();
    match video {
        Some(VideoCodec::H264) => labels.push("avc1.42E01E"),
        Some(VideoCodec::Hevc) => labels.push("hvc1"),
        Some(VideoCodec::Vp8) => labels.push("vp8"),
        Some(VideoCodec::Vp9) => labels.push("vp9"),
        Some(VideoCodec::Av1) => labels.push("av01.0.04M.08"),
        None => {}
    }
    match audio {
        Some(AudioCodec::Opus) => labels.push("opus"),
        Some(AudioCodec::Aac) => labels.push("mp4a.40.2"),
        Some(AudioCodec::Vorbis) => labels.push("vorbis"),
        _ => {}
    }
    labels.join(",")
}

/// Works out the container and codecs for a `MediaRecorder` MIME type
/// ("video/webm;codecs=vp9,opus"). An empty type picks WebM. `None` means the
/// type is not one Aries can record.
fn plan(mime_type: &str, wants_video: bool, wants_audio: bool) -> Option<Plan> {
    let lowered = mime_type.trim().to_ascii_lowercase();
    let (base, parameters) = lowered.split_once(';').unwrap_or((lowered.as_str(), ""));
    let base = base.trim();
    let audio_only = base.starts_with("audio/") || (base.is_empty() && !wants_video);
    let container = match base {
        "" | "video/webm" | "audio/webm" => Container::WebM,
        "video/mp4" | "audio/mp4" => Container::Mp4,
        _ => return None,
    };
    let listed: Vec<&str> = parameters
        .split_once("codecs=")
        .map(|(_, list)| list.trim_matches(|c: char| c == '"' || c == '\'' || c.is_whitespace()))
        .map(|list| list.split([',', ' ']).filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();

    let mut video = None;
    let mut audio = None;
    for codec in &listed {
        match *codec {
            "vp8" => video = Some(VideoCodec::Vp8),
            "vp9" | "vp09" => video = Some(VideoCodec::Vp9),
            part if part.starts_with("vp09") => video = Some(VideoCodec::Vp9),
            part if part.starts_with("av01") || part == "av1" => video = Some(VideoCodec::Av1),
            part if part.starts_with("avc1") || part == "h264" => video = Some(VideoCodec::H264),
            "opus" => audio = Some(AudioCodec::Opus),
            "vorbis" => audio = Some(AudioCodec::Vorbis),
            part if part.starts_with("mp4a") => audio = Some(AudioCodec::Aac),
            _ => return None,
        }
    }
    if audio_only {
        video = None;
    } else if wants_video && video.is_none() {
        video = Some(match container {
            Container::WebM => VideoCodec::Vp8,
            Container::Mp4 => VideoCodec::H264,
        });
    } else if !wants_video && listed.is_empty() {
        video = None;
    }
    if wants_audio && audio.is_none() {
        audio = Some(match container {
            Container::WebM => AudioCodec::Opus,
            Container::Mp4 => AudioCodec::Aac,
        });
    } else if !wants_audio && listed.is_empty() {
        audio = None;
    }
    // Containers only hold some codecs.
    let video_fits = match (container, video) {
        (_, None) => true,
        (Container::WebM, Some(codec)) => {
            matches!(codec, VideoCodec::Vp8 | VideoCodec::Vp9 | VideoCodec::Av1 | VideoCodec::H264)
        }
        (Container::Mp4, Some(codec)) => {
            matches!(codec, VideoCodec::H264 | VideoCodec::Vp9 | VideoCodec::Av1 | VideoCodec::Hevc)
        }
    };
    let audio_fits = match (container, audio) {
        (_, None) => true,
        (Container::WebM, Some(codec)) => matches!(codec, AudioCodec::Opus | AudioCodec::Vorbis),
        (Container::Mp4, Some(codec)) => matches!(codec, AudioCodec::Aac | AudioCodec::Opus),
    };
    if !video_fits || !audio_fits || (video.is_none() && audio.is_none()) {
        return None;
    }
    let family = if video.is_some() { "video" } else { "audio" };
    let extension = if container == Container::WebM { "webm" } else { "mp4" };
    Some(Plan {
        container,
        video,
        audio,
        mime: format!("{family}/{extension};codecs={}", codec_label(video, audio)),
    })
}

/// `MediaRecorder.isTypeSupported`: the type is valid and this build has the
/// encoders and the muxer for it.
pub fn is_type_supported(mime_type: &str) -> bool {
    let Some(plan) = plan(mime_type, !mime_type.trim().starts_with("audio/"), true) else {
        return false;
    };
    quiet_ffmpeg_logs();
    let muxer = rsmpeg::avformat::AVOutputFormat::guess_format(Some(plan.container.muxer()), None, None);
    muxer.is_some()
        && plan.video.is_none_or(|codec| {
            crate::encoder::is_video_encoder_supported(
                &video_probe_string(codec),
                64,
                64,
            )
        })
        && plan.audio.is_none_or(|codec| {
            crate::encoder::is_audio_encoder_supported(
                audio_probe_string(codec),
                48_000,
                2,
            )
        })
}

fn video_probe_string(codec: VideoCodec) -> String {
    match codec {
        VideoCodec::H264 => "avc1.42E01E",
        VideoCodec::Hevc => "hvc1.1.6.L93.B0",
        VideoCodec::Vp8 => "vp8",
        VideoCodec::Vp9 => "vp09.00.10.08",
        VideoCodec::Av1 => "av01.0.04M.08",
    }
    .to_owned()
}

fn audio_probe_string(codec: AudioCodec) -> &'static str {
    match codec {
        AudioCodec::Aac => "mp4a.40.2",
        AudioCodec::Vorbis => "vorbis",
        _ => "opus",
    }
}

/// Video part of a recording.
#[derive(Clone, Copy, Debug)]
pub struct RecorderVideo {
    pub width: u32,
    pub height: u32,
    pub framerate: f64,
    pub bitrate: Option<u64>,
}

/// Audio part of a recording.
#[derive(Clone, Copy, Debug)]
pub struct RecorderAudio {
    pub sample_rate: u32,
    pub channels: u32,
    pub bitrate: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct RecorderConfig {
    /// `MediaRecorderOptions.mimeType`; empty picks WebM.
    pub mime_type: String,
    pub video: Option<RecorderVideo>,
    pub audio: Option<RecorderAudio>,
}

struct VideoTrack {
    encoder: RawVideoEncoder,
    stream: usize,
    last_timestamp: Option<i64>,
}

struct AudioTrack {
    encoder: RawAudioEncoder,
    stream: usize,
}

pub struct Recorder {
    output: AVFormatContextOutput,
    sink: Arc<Mutex<Vec<u8>>>,
    video: Option<VideoTrack>,
    audio: Option<AudioTrack>,
    /// Timestamp of the first picture or sound; everything is shifted to start at 0.
    origin_us: Option<i64>,
    mime: String,
    finished: bool,
}

impl Recorder {
    pub fn new(config: &RecorderConfig) -> Result<Self> {
        quiet_ffmpeg_logs();
        ensure!(
            config.video.is_some() || config.audio.is_some(),
            "a recording needs at least one track"
        );
        let plan = plan(&config.mime_type, config.video.is_some(), config.audio.is_some())
            .ok_or_else(|| anyhow!("unsupported recording type {:?}", config.mime_type))?;
        let h264 = plan.video == Some(VideoCodec::H264);

        let video_encoder = match (config.video, plan.video) {
            (Some(video), Some(codec)) => Some(RawVideoEncoder::new(
                codec,
                // Even sizes keep every codec happy.
                video.width & !1,
                video.height & !1,
                video.bitrate,
                video.framerate,
                true,
                h264 || plan.container == Container::Mp4,
            )?),
            _ => None,
        };
        let audio_encoder = match (config.audio, plan.audio) {
            (Some(audio), Some(codec)) => Some(RawAudioEncoder::new(
                codec,
                audio.sample_rate,
                audio.channels,
                audio.bitrate,
            )?),
            _ => None,
        };

        let sink = Arc::new(Mutex::new(Vec::new()));
        let writer = sink.clone();
        let io = AVIOContextCustom::alloc_context(
            AVMem::new(32 * 1024),
            true,
            Vec::new(),
            None,
            Some(Box::new(move |_, bytes| {
                writer
                    .lock()
                    .map(|mut sink| sink.extend_from_slice(bytes))
                    .map_or(-(ffi::EIO as i32), |()| bytes.len() as i32)
            })),
            // No seek callback: the muxer treats the output as a live stream.
            None,
        );
        let mut output = AVFormatContextOutput::builder()
            .format_name(plan.container.muxer())
            .io_context(AVIOContextContainer::Custom(io))
            .build()?;

        let mut video = None;
        if let Some(encoder) = video_encoder {
            let mut stream = output.new_stream();
            stream.set_codecpar(encoder.parameters());
            stream.set_time_base(MICROSECONDS);
            let index = stream.index as usize;
            video = Some(VideoTrack { encoder, stream: index, last_timestamp: None });
        }
        let mut audio = None;
        if let Some(encoder) = audio_encoder {
            let mut stream = output.new_stream();
            stream.set_codecpar(encoder.parameters());
            stream.set_time_base(encoder.time_base());
            let index = stream.index as usize;
            audio = Some(AudioTrack { encoder, stream: index });
        }

        let mut options = Some(match plan.container {
            Container::WebM => AVDictionary::new(c"live", c"1", 0),
            Container::Mp4 => AVDictionary::new(
                c"movflags",
                c"frag_keyframe+empty_moov+default_base_moof",
                0,
            )
            .set(c"frag_duration", c"1000000", 0),
        });
        output.write_header(&mut options)?;

        Ok(Self {
            output,
            sink,
            video,
            audio,
            origin_us: None,
            mime: plan.mime,
            finished: false,
        })
    }

    /// `MediaRecorder.mimeType`.
    pub fn mime_type(&self) -> &str {
        &self.mime
    }

    pub fn has_video(&self) -> bool {
        self.video.is_some()
    }

    pub fn has_audio(&self) -> bool {
        self.audio.is_some()
    }

    fn relative(&mut self, timestamp_us: i64) -> i64 {
        let origin = *self.origin_us.get_or_insert(timestamp_us);
        (timestamp_us - origin).max(0)
    }

    /// Adds one picture (packed RGBA8). Pictures that do not move forward in
    /// time are dropped, because the container needs increasing timestamps.
    pub fn push_video(&mut self, rgba: &[u8], width: u32, height: u32, timestamp_us: i64) -> Result<()> {
        ensure!(!self.finished, "recording has stopped");
        let timestamp = self.relative(timestamp_us);
        let Some(track) = self.video.as_mut() else {
            bail!("this recording has no video track");
        };
        if track.last_timestamp.is_some_and(|last| timestamp <= last) {
            return Ok(());
        }
        track.last_timestamp = Some(timestamp);
        let packets = track
            .encoder
            .encode(rgba, width, height, timestamp, None, false)?;
        let stream = track.stream;
        self.write(packets, stream, MICROSECONDS)
    }

    /// Adds interleaved f32 sound that starts at `timestamp_us`.
    pub fn push_audio(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        channels: u32,
        timestamp_us: i64,
    ) -> Result<()> {
        ensure!(!self.finished, "recording has stopped");
        let timestamp = self.relative(timestamp_us);
        let Some(track) = self.audio.as_mut() else {
            bail!("this recording has no audio track");
        };
        let packets = track.encoder.push(samples, sample_rate, channels, timestamp)?;
        let (stream, time_base) = (track.stream, track.encoder.time_base());
        self.write(packets, stream, time_base)
    }

    /// Container bytes written since the last call (a `dataavailable` blob).
    pub fn take_data(&mut self) -> Vec<u8> {
        self.sink
            .lock()
            .map(|mut sink| std::mem::take(&mut *sink))
            .unwrap_or_default()
    }

    /// Flushes the encoders, finishes the container, and returns the last bytes.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        if !self.finished {
            self.finished = true;
            if let Some(track) = self.video.as_mut() {
                let packets = track.encoder.flush()?;
                let stream = track.stream;
                self.write(packets, stream, MICROSECONDS)?;
            }
            if let Some(track) = self.audio.as_mut() {
                let packets = track.encoder.flush()?;
                let (stream, time_base) = (track.stream, track.encoder.time_base());
                self.write(packets, stream, time_base)?;
            }
            self.output.write_trailer()?;
        }
        Ok(self.take_data())
    }

    fn write(&mut self, packets: Vec<AVPacket>, stream: usize, from: ffi::AVRational) -> Result<()> {
        let to = self.output.streams()[stream].time_base;
        for mut packet in packets {
            packet.set_stream_index(stream as i32);
            packet.rescale_ts(from, to);
            self.output.interleaved_write_frame(&mut packet)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_containers_from_mime_types() {
        let webm = plan("video/webm;codecs=vp9,opus", true, true).unwrap();
        assert_eq!((webm.video, webm.audio), (Some(VideoCodec::Vp9), Some(AudioCodec::Opus)));
        assert_eq!(webm.mime, "video/webm;codecs=vp9,opus");
        let default = plan("", true, true).unwrap();
        assert_eq!(default.container, Container::WebM);
        assert_eq!(default.video, Some(VideoCodec::Vp8));
        let mp4 = plan("video/mp4", true, true).unwrap();
        assert_eq!((mp4.video, mp4.audio), (Some(VideoCodec::H264), Some(AudioCodec::Aac)));
        let audio = plan("audio/webm", false, true).unwrap();
        assert_eq!((audio.video, audio.audio), (None, Some(AudioCodec::Opus)));
        assert!(plan("video/avi", true, true).is_none());
        assert!(plan("video/webm;codecs=aac", true, true).is_none());
    }
}
