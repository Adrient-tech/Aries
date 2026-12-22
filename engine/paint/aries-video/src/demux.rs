//! Reads MP4, WebM, Ogg, MP3, FLAC and WAV from memory with FFmpeg, and
//! plays whole files (`<video src>` / `<audio src>`) with picture and sound.

use anyhow::{Result, anyhow, ensure};
use bytes::Bytes;
use parking_lot::Mutex;
use rsmpeg::avcodec::AVPacket;
use rsmpeg::avformat::{
    AVFormatContextInput, AVIOContextContainer, AVIOContextCustom, AVInputFormat,
};
use rsmpeg::avutil::{AVDictionary, AVMem};
use rsmpeg::ffi;
use std::sync::Arc;

use super::audio::{AudioPlayback, FileAudio};
use super::container::Container;
use super::video_decoder::{Decoded, MICROSECONDS, OutputLimit, VideoDecoder, VideoFrame, is_supported_video};

#[derive(Clone, Copy, Debug)]
pub struct VideoMetadata {
    pub width: u32,
    pub height: u32,
    pub duration: Option<f64>,
}

/// Step between the clock frames an audio-only file reports.
const AUDIO_ONLY_STEP: f64 = 0.25;

/// A whole media file. Video, audio, or both.
pub struct MediaFile {
    video: Option<FileVideo>,
    audio: Option<FileAudio>,
    metadata: VideoMetadata,
    /// Audio-only files report empty 1x1 frames so the element's clock,
    /// `timeupdate` and `ended` work the same as for video.
    silent_frame: Arc<aries_image::RgbaImage>,
    next_clock_frame: f64,
}

struct FileVideo {
    input: VideoTrack,
    decoder: VideoDecoder,
    start: i64,
    next_timestamp: f64,
    draining: bool,
}

impl MediaFile {
    pub fn open(bytes: Bytes, playback: Option<AudioPlayback>) -> Result<Self> {
        Self::open_with_limit(bytes, playback, OutputLimit::default())
    }

    /// Like `open`, with the displayed size the decoder may convert down to.
    pub fn open_with_limit(
        bytes: Bytes,
        playback: Option<AudioPlayback>,
        limit: OutputLimit,
    ) -> Result<Self> {
        Self::open_source(InputSource::Parts(vec![bytes]), playback, limit)
    }

    /// Opens a file read over HTTP byte ranges; reads wait for the network.
    pub fn open_ranged(
        resource: Arc<crate::ranged::RangedResource>,
        playback: Option<AudioPlayback>,
        limit: OutputLimit,
    ) -> Result<Self> {
        Self::open_source(InputSource::Ranged(resource), playback, limit)
    }

    pub(crate) fn open_source(
        source: InputSource,
        playback: Option<AudioPlayback>,
        limit: OutputLimit,
    ) -> Result<Self> {
        let video = VideoTrack::open_source(None, source.clone()).ok().map(|input| {
            let stream = &input.input.format.streams()[input.input.stream];
            let start = if stream.start_time == ffi::AV_NOPTS_VALUE {
                0
            } else {
                stream.start_time
            };
            let start = rescale(start, input.input.time_base, MICROSECONDS);
            (input, start)
        });
        let video = match video {
            Some((input, start)) => Some(FileVideo {
                decoder: {
                    let mut decoder = input.decoder(false)?;
                    decoder.set_output_limit(limit);
                    decoder
                },
                input,
                start,
                next_timestamp: 0.0,
                draining: false,
            }),
            None => None,
        };
        let audio = playback.and_then(|playback| FileAudio::open_source(source.clone(), playback).ok());
        ensure!(
            video.is_some() || audio.is_some(),
            "no supported audio or video track"
        );
        let metadata = match &video {
            Some(video) => video.input.metadata,
            None => VideoMetadata {
                width: 0,
                height: 0,
                duration: container_duration(source)?,
            },
        };
        Ok(Self {
            video,
            audio,
            metadata,
            silent_frame: Arc::new(aries_image::RgbaImage::try_new(1, 1, vec![0; 4])?),
            next_clock_frame: 0.0,
        })
    }

    pub fn metadata(&self) -> VideoMetadata {
        self.metadata
    }

    /// Seek to a keyframe at or before the requested presentation time.
    pub fn seek(&mut self, seconds: f64) -> Result<()> {
        ensure!(seconds.is_finite() && seconds >= 0.0, "invalid media time");
        if let Some(video) = &mut self.video {
            let timestamp = ((seconds * 1_000_000.0) as i64).saturating_add(video.start);
            video.input.input.seek_micros(timestamp)?;
            video.decoder.reset();
            video.draining = false;
            video.next_timestamp = seconds;
        }
        if let Some(audio) = &mut self.audio {
            audio.seek(seconds)?;
        }
        self.next_clock_frame = (seconds / AUDIO_ONLY_STEP).floor() * AUDIO_ONLY_STEP;
        Ok(())
    }

    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>> {
        let Some(video) = &mut self.video else {
            return self.next_clock_frame();
        };
        let frame = loop {
            match video.decoder.receive()? {
                Decoded::Frame(frame) => {
                    break Some(video.decoder.frame(
                        frame,
                        video.start,
                        &mut video.next_timestamp,
                    )?);
                }
                Decoded::NeedsPacket if !video.draining => {
                    let packet = video.input.input.read_packet()?;
                    video.draining = packet.is_none();
                    video.decoder.send(packet.as_ref())?;
                }
                Decoded::NeedsPacket | Decoded::EndOfStream => break None,
            }
        };
        if let Some(audio) = &mut self.audio {
            let playhead = frame
                .as_ref()
                .map_or(video.next_timestamp, |frame| frame.timestamp);
            // Audio problems must not stop the picture.
            let _ = audio.fill(playhead);
        }
        Ok(frame)
    }

    fn next_clock_frame(&mut self) -> Result<Option<VideoFrame>> {
        let time = self.next_clock_frame;
        let past_end = match self.metadata.duration {
            Some(duration) => time >= duration,
            None => self.audio.as_ref().is_none_or(FileAudio::ended),
        };
        if past_end {
            return Ok(None);
        }
        if let Some(audio) = &mut self.audio {
            audio.fill(time)?;
        }
        self.next_clock_frame += AUDIO_ONLY_STEP;
        let duration = self
            .metadata
            .duration
            .map_or(AUDIO_ONLY_STEP, |end| (end - time).min(AUDIO_ONLY_STEP));
        Ok(Some(VideoFrame::software(time, duration, self.silent_frame.clone())))
    }
}

/// Video codecs this machine's GPU really decodes through VA-API, as
/// `video_decoder::HW_*` bits. Probed once by decoding a tiny sample of each
/// codec with a hardware-only decoder and checking that the picture came out
/// as a VA-API surface. 0 without a device or with `ARIES_HW_DECODE=0`.
pub fn hardware_video_codecs() -> u8 {
    static PROBED: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *PROBED.get_or_init(|| {
        if std::env::var("ARIES_HW_DECODE").is_ok_and(|value| value == "0") {
            return 0;
        }
        use super::video_decoder::{HW_AV1, HW_H264, HW_HEVC, HW_VP8, HW_VP9};
        let samples: [(u8, &'static [u8]); 5] = [
            (HW_H264, include_bytes!("../tests/fixtures/primary-colors.mp4")),
            (HW_HEVC, include_bytes!("../tests/fixtures/hevc.mp4")),
            (HW_VP8, include_bytes!("../tests/fixtures/vp8-vorbis.webm")),
            (HW_VP9, include_bytes!("../tests/fixtures/vp9-opus.webm")),
            (HW_AV1, include_bytes!("../tests/fixtures/av1.mp4")),
        ];
        let mut bits = 0;
        for (bit, sample) in samples {
            if decodes_on_gpu(sample).unwrap_or(false) {
                bits |= bit;
            }
        }
        if std::env::var_os("ARIES_DEBUG_MEDIA").is_some() {
            eprintln!("[media] VA-API decodes codec bits {bits:#07b}");
        }
        bits
    })
}

fn decodes_on_gpu(sample: &'static [u8]) -> Result<bool> {
    let mut track = VideoTrack::open(None, vec![Bytes::from_static(sample)])?;
    let parameters = track.input.format.streams()[track.input.stream].codecpar();
    let Some(mut decoder) = VideoDecoder::new_hardware(&parameters, true) else {
        return Ok(false);
    };
    drop(parameters);
    for _ in 0..64 {
        match decoder.receive() {
            Ok(Decoded::Frame(frame)) => return Ok(frame.format == ffi::AV_PIX_FMT_VAAPI),
            Ok(Decoded::NeedsPacket) => match track.read_packet()? {
                Some(packet) => {
                    if decoder.send(Some(&packet)).is_err() {
                        return Ok(false);
                    }
                }
                None => {
                    let _ = decoder.send(None);
                }
            },
            Ok(Decoded::EndOfStream) | Err(_) => return Ok(false),
        }
    }
    Ok(false)
}

fn container_duration(source: InputSource) -> Result<Option<f64>> {
    let format = open_input_source(None, source)?;
    Ok((format.duration > 0).then(|| as_seconds(format.duration)))
}

/// One track of a demuxer, with packet times in microseconds.
pub(super) struct TrackInput {
    pub(super) format: AVFormatContextInput,
    pub(super) stream: usize,
    pub(super) time_base: ffi::AVRational,
}

impl TrackInput {
    pub(super) fn new(
        format: AVFormatContextInput,
        stream: usize,
        time_base: ffi::AVRational,
    ) -> Self {
        Self {
            format,
            stream,
            time_base,
        }
    }

    pub(super) fn read_packet(&mut self) -> Result<Option<AVPacket>> {
        while let Some(mut packet) = self.format.read_packet()? {
            if packet.stream_index == self.stream as i32 {
                packet.rescale_ts(self.time_base, MICROSECONDS);
                return Ok(Some(packet));
            }
        }
        Ok(None)
    }

    pub(super) fn seek_micros(&mut self, timestamp: i64) -> Result<()> {
        self.format.seek(
            self.stream as i32,
            rescale(timestamp, MICROSECONDS, self.time_base),
            ffi::AVSEEK_FLAG_BACKWARD as i32,
        )?;
        Ok(())
    }

    pub(super) fn seek(&mut self, seconds: f64) -> Result<()> {
        self.seek_micros((seconds.max(0.0) * 1_000_000.0) as i64)
    }
}

/// The video track of a file or of a Media Source segment.
pub(super) struct VideoTrack {
    pub(super) input: TrackInput,
    pub(super) metadata: VideoMetadata,
}

impl VideoTrack {
    pub(super) fn open(kind: Option<Container>, parts: Vec<Bytes>) -> Result<Self> {
        Self::open_source(kind, InputSource::Parts(parts))
    }

    pub(super) fn open_source(kind: Option<Container>, source: InputSource) -> Result<Self> {
        let format = open_input_source(kind, source)?;
        let (video_stream, stream) = format
            .streams()
            .iter()
            .enumerate()
            .find(|(_, stream)| {
                let parameters = stream.codecpar();
                parameters.codec_type == ffi::AVMEDIA_TYPE_VIDEO
                    && is_supported_video(parameters.codec_id)
                    && stream.disposition & ffi::AV_DISPOSITION_ATTACHED_PIC as i32 == 0
            })
            .ok_or_else(|| anyhow!("no supported video track"))?;
        let parameters = stream.codecpar();
        let time_base = stream.time_base;
        ensure!(
            time_base.num > 0 && time_base.den > 0,
            "invalid video time base"
        );
        let duration = if stream.duration > 0 {
            Some(as_seconds(rescale(
                stream.duration,
                time_base,
                MICROSECONDS,
            )))
        } else {
            (format.duration > 0).then(|| as_seconds(format.duration))
        };
        let metadata = VideoMetadata {
            width: u32::try_from(parameters.width)?,
            height: u32::try_from(parameters.height)?,
            duration,
        };
        drop(parameters);
        Ok(Self {
            input: TrackInput::new(format, video_stream, time_base),
            metadata,
        })
    }

    pub(super) fn decoder(&self, low_latency: bool) -> Result<VideoDecoder> {
        let stream = &self.input.format.streams()[self.input.stream];
        let mut decoder = VideoDecoder::new(&stream.codecpar(), low_latency)?;
        // Playback pictures may leave the decoder as GPU surfaces.
        decoder.enable_surface_export();
        Ok(decoder)
    }

    pub(super) fn read_packet(&mut self) -> Result<Option<AVPacket>> {
        self.input.read_packet()
    }
}

/// Opens a demuxer over in-memory bytes. `kind` forces the container for
/// Media Source segments; `None` lets FFmpeg detect the file type.
pub(super) fn open_input(
    kind: Option<Container>,
    parts: Vec<Bytes>,
) -> Result<AVFormatContextInput> {
    open_input_source(kind, InputSource::Parts(parts))
}

/// Where a demuxer reads from: bytes in memory, or a file fetched over HTTP
/// byte ranges.
#[derive(Clone)]
pub(crate) enum InputSource {
    Parts(Vec<Bytes>),
    Ranged(Arc<crate::ranged::RangedResource>),
}

pub(super) fn open_input_source(
    kind: Option<Container>,
    source: InputSource,
) -> Result<AVFormatContextInput> {
    quiet_ffmpeg_logs();
    let io = match source {
        InputSource::Parts(parts) => open_memory(parts),
        InputSource::Ranged(resource) => open_ranged(resource),
    };
    // Never let an externally supplied data reference open another input.
    let mut options = Some(AVDictionary::new(c"enable_drefs", c"0", 0));
    let format = match kind {
        Some(Container::Mp4) => Some(c"mov"),
        Some(Container::WebM) => Some(c"matroska"),
        None => None,
    }
    .map(|name| {
        AVInputFormat::find(name).ok_or_else(|| anyhow!("FFmpeg demuxer is unavailable"))
    })
    .transpose()?;
    let builder = AVFormatContextInput::builder()
        .io_context(AVIOContextContainer::Custom(io))
        .options(&mut options);
    Ok(match &format {
        // Segments carry their configuration in the init bytes.
        Some(format) => builder.format(format).probe_stream_info(false).open()?,
        // Files may need a few packets to learn sizes and durations.
        None => builder.probe_stream_info(true).open()?,
    })
}

/// FFmpeg prints decoder notes (such as a hardware fallback) to stderr.
/// Keep them off unless `ARIES_DEBUG_MEDIA` is set.
pub(super) fn quiet_ffmpeg_logs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let level = if std::env::var_os("ARIES_DEBUG_MEDIA").is_some() {
            ffi::AV_LOG_INFO
        } else {
            ffi::AV_LOG_FATAL
        };
        // Sets one global integer inside FFmpeg.
        unsafe { ffi::av_log_set_level(level as i32) };
    });
}

pub(super) fn rescale(timestamp: i64, from: ffi::AVRational, to: ffi::AVRational) -> i64 {
    // Time bases are checked when a track is opened. MICROSECONDS is constant.
    unsafe { ffi::av_rescale_q(timestamp, from, to) }
}

pub(super) fn as_seconds(microseconds: i64) -> f64 {
    microseconds as f64 / 1_000_000.0
}

struct MemoryInput {
    parts: Vec<Bytes>,
    position: i64,
    len: i64,
}

impl MemoryInput {
    fn read(&mut self, out: &mut [u8]) -> i32 {
        let mut start = self.position as usize;
        let mut written = 0;
        for part in &self.parts {
            if start >= part.len() {
                start -= part.len();
                continue;
            }
            let n = (part.len() - start).min(out.len() - written);
            out[written..written + n].copy_from_slice(&part[start..start + n]);
            written += n;
            start = 0;
            if written == out.len() {
                break;
            }
        }
        self.position += written as i64;
        if written == 0 {
            ffi::AVERROR_EOF
        } else {
            written as i32
        }
    }

    fn seek(&mut self, offset: i64, whence: i32) -> i64 {
        let origin = match whence & !(ffi::AVSEEK_FORCE as i32) {
            0 => 0,
            1 => self.position,
            2 => self.len,
            size if size == ffi::AVSEEK_SIZE as i32 => return self.len,
            _ => return -i64::from(ffi::EINVAL),
        };
        if let Some(position) = origin
            .checked_add(offset)
            .filter(|&position| (0..=self.len).contains(&position))
        {
            self.position = position;
            position
        } else {
            -i64::from(ffi::EINVAL)
        }
    }
}

fn open_ranged(resource: Arc<crate::ranged::RangedResource>) -> AVIOContextCustom {
    let input = Arc::new(Mutex::new(crate::ranged::RangedInput { resource, position: 0 }));
    let reader = input.clone();
    // A larger buffer: every refill may wait for the network.
    AVIOContextCustom::alloc_context(
        AVMem::new(256 * 1024),
        false,
        Vec::new(),
        Some(Box::new(move |_, out| reader.lock().read(out))),
        None,
        Some(Box::new(move |_, offset, whence| input.lock().seek(offset, whence))),
    )
}

fn open_memory(parts: Vec<Bytes>) -> AVIOContextCustom {
    let len = parts.iter().map(|part| part.len() as i64).sum();
    let input = Arc::new(Mutex::new(MemoryInput {
        parts,
        position: 0,
        len,
    }));
    let reader = input.clone();
    AVIOContextCustom::alloc_context(
        AVMem::new(32 * 1024),
        false,
        Vec::new(),
        Some(Box::new(move |_, out| reader.lock().read(out))),
        None,
        Some(Box::new(move |_, offset, whence| {
            input.lock().seek(offset, whence)
        })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drains_and_seeks_h264_frames_in_presentation_order() {
        let bytes = Bytes::from_static(include_bytes!("../tests/fixtures/primary-colors.mp4"));
        let mut decoder = MediaFile::open(bytes, None).unwrap();
        let metadata = decoder.metadata();
        assert_eq!((metadata.width, metadata.height), (48, 32));
        assert_eq!(metadata.duration, Some(2.0));

        for index in 0..8 {
            let frame = decoder.next_frame().unwrap().unwrap();
            assert_eq!(frame.timestamp, f64::from(index) / 4.0);
            assert_eq!(frame.duration, 0.25);
            let pixel = &frame.image.rgba[..4];
            let dominant = if index < 4 { 0 } else { 2 };
            assert!(pixel[dominant] > 240, "{pixel:?}");
            assert!(pixel[2 - dominant] < 12, "{pixel:?}");
            assert_eq!(pixel[3], 255);
        }
        assert!(decoder.next_frame().unwrap().is_none());

        decoder.seek(1.5).unwrap();
        let frame = decoder.next_frame().unwrap().unwrap();
        assert_eq!(frame.timestamp, 1.0);
        assert!(frame.image.rgba[2] > 240);
    }

    fn fixture(name: &str) -> Bytes {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        Bytes::from(std::fs::read(path).unwrap())
    }

    #[test]
    fn decodes_every_web_video_codec_with_sound() {
        for (name, has_audio) in [
            ("vp9-opus.webm", true),
            ("vp8-vorbis.webm", true),
            ("av1.mp4", false),
            ("hevc.mp4", false),
        ] {
            let playback = AudioPlayback::default();
            let mut file = MediaFile::open(fixture(name), Some(playback.clone())).unwrap();
            let metadata = file.metadata();
            assert_eq!((metadata.width, metadata.height), (96, 64), "{name}");
            let mut frames = 0;
            while let Some(frame) = file.next_frame().unwrap() {
                assert_eq!(frame.image.width, 96, "{name}");
                frames += 1;
            }
            assert!(frames >= 9, "{name}: {frames} frames");
            assert_eq!(playback.sample_count() > 0, has_audio, "{name}");
        }
    }

    #[test]
    fn plays_audio_only_files_on_a_clock() {
        for name in ["tone.mp3", "tone.ogg", "tone.flac", "tone.wav"] {
            let playback = AudioPlayback::default();
            let mut file = MediaFile::open(fixture(name), Some(playback.clone())).unwrap();
            let duration = file.metadata().duration.unwrap();
            assert!((0.4..1.2).contains(&duration), "{name}: {duration}");
            let mut last = -1.0;
            while let Some(frame) = file.next_frame().unwrap() {
                assert!(frame.timestamp > last);
                last = frame.timestamp;
            }
            assert!(last >= duration - 0.3, "{name}: ended at {last}");
            assert!(playback.sample_count() > 0, "{name}");
            file.seek(0.0).unwrap();
            assert!(file.next_frame().unwrap().is_some());
        }
    }

    #[test]
    fn media_source_accepts_webm_vp9_and_opus() {
        let bytes = fixture("vp9-opus.webm");
        let mut video = crate::fragmented::FragmentedVideo::default();
        let playback = AudioPlayback::default();
        let mut audio = crate::audio::FragmentedAudio::new(playback.clone());
        let mut audio_ranges = Vec::new();
        for chunk in bytes.chunks(1000) {
            video.append(Bytes::copy_from_slice(chunk), 0.0).unwrap();
            audio_ranges = audio.append(Bytes::copy_from_slice(chunk), 0.0).unwrap();
        }
        let metadata = video.metadata().unwrap();
        assert_eq!((metadata.width, metadata.height), (96, 64));
        assert!(!audio_ranges.is_empty());
        assert!(playback.sample_count() > 0);
        video.end();
        let mut frames = 0;
        loop {
            match video.next_frame().unwrap() {
                crate::fragmented::ReadFragment::Frame(_) => frames += 1,
                crate::fragmented::ReadFragment::End => break,
                crate::fragmented::ReadFragment::Waiting => panic!("ended track waited"),
            }
        }
        assert!(frames >= 9, "{frames} frames");
    }
}
