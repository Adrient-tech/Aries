//! Decoding side of the WebCodecs API (`VideoDecoder`, `AudioDecoder`,
//! `ImageDecoder`) on the FFmpeg that Aries already links for playback.
//!
//! Everything here is plain Rust with no JavaScript types, so the renderer
//! (`aries-renderer-v8`, `context_bootstrap/webcodecs`) can call it from a
//! binding and the tests can call it directly. Video decoding reuses the
//! playback `VideoDecoder` (VA-API when the GPU can, dav1d for AV1, threaded
//! software otherwise), so `hardwareAcceleration` is not a separate switch:
//! set `ARIES_HW_DECODE=0` to force software, as for playback.
//!
//! Timestamps are microseconds, like WebCodecs.

use anyhow::{Result, anyhow, bail, ensure};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avutil::{AVChannelLayout, AVFrame};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rsmpeg::swresample::SwrContext;

use crate::demux::quiet_ffmpeg_logs;
use crate::video_decoder::{Decoded, MICROSECONDS, VideoDecoder};

/// Video codecs WebCodecs can name that this build decodes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoCodec {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
}

impl VideoCodec {
    pub(crate) fn codec_id(self) -> ffi::AVCodecID {
        match self {
            Self::H264 => ffi::AV_CODEC_ID_H264,
            Self::Hevc => ffi::AV_CODEC_ID_HEVC,
            Self::Vp8 => ffi::AV_CODEC_ID_VP8,
            Self::Vp9 => ffi::AV_CODEC_ID_VP9,
            Self::Av1 => ffi::AV_CODEC_ID_AV1,
        }
    }
}

/// Audio codecs WebCodecs can name that this build decodes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioCodec {
    Opus,
    Vorbis,
    Flac,
    Mp3,
    Aac,
    PcmU8,
    PcmS16,
    PcmS24,
    PcmS32,
    PcmF32,
    Ulaw,
    Alaw,
}

impl AudioCodec {
    pub(crate) fn codec_id(self) -> ffi::AVCodecID {
        match self {
            Self::Opus => ffi::AV_CODEC_ID_OPUS,
            Self::Vorbis => ffi::AV_CODEC_ID_VORBIS,
            Self::Flac => ffi::AV_CODEC_ID_FLAC,
            Self::Mp3 => ffi::AV_CODEC_ID_MP3,
            Self::Aac => ffi::AV_CODEC_ID_AAC,
            Self::PcmU8 => ffi::AV_CODEC_ID_PCM_U8,
            Self::PcmS16 => ffi::AV_CODEC_ID_PCM_S16LE,
            Self::PcmS24 => ffi::AV_CODEC_ID_PCM_S24LE,
            Self::PcmS32 => ffi::AV_CODEC_ID_PCM_S32LE,
            Self::PcmF32 => ffi::AV_CODEC_ID_PCM_F32LE,
            Self::Ulaw => ffi::AV_CODEC_ID_PCM_MULAW,
            Self::Alaw => ffi::AV_CODEC_ID_PCM_ALAW,
        }
    }
}

/// Maps a WebCodecs codec string ("avc1.64001f", "vp09.00.10.08", "av01...")
/// to a codec. `None` means the string is not a codec Aries knows.
pub fn parse_video_codec(codec: &str) -> Option<VideoCodec> {
    let codec = codec.trim();
    let family = codec.split('.').next()?;
    let has_parameters = codec.contains('.');
    match family {
        "avc1" | "avc3" if has_parameters => Some(VideoCodec::H264),
        "hev1" | "hvc1" if has_parameters => Some(VideoCodec::Hevc),
        "vp8" if !has_parameters => Some(VideoCodec::Vp8),
        "vp09" if has_parameters => Some(VideoCodec::Vp9),
        "av01" if has_parameters => Some(VideoCodec::Av1),
        _ => None,
    }
}

/// Maps a WebCodecs audio codec string ("opus", "mp4a.40.2", "pcm-s16") to a codec.
pub fn parse_audio_codec(codec: &str) -> Option<AudioCodec> {
    match codec.trim() {
        "opus" => Some(AudioCodec::Opus),
        "vorbis" => Some(AudioCodec::Vorbis),
        "flac" => Some(AudioCodec::Flac),
        "mp3" | "mp4a.6b" | "mp4a.69" => Some(AudioCodec::Mp3),
        "mp4a.40.2" | "mp4a.40.02" | "mp4a.40.5" | "mp4a.40.05" | "mp4a.40.29" => {
            Some(AudioCodec::Aac)
        }
        "pcm-u8" => Some(AudioCodec::PcmU8),
        "pcm-s16" => Some(AudioCodec::PcmS16),
        "pcm-s24" => Some(AudioCodec::PcmS24),
        "pcm-s32" => Some(AudioCodec::PcmS32),
        "pcm-f32" => Some(AudioCodec::PcmF32),
        "ulaw" => Some(AudioCodec::Ulaw),
        "alaw" => Some(AudioCodec::Alaw),
        _ => None,
    }
}

fn video_decoder_available(codec: VideoCodec) -> bool {
    if codec == VideoCodec::Av1 {
        return AVCodec::find_decoder_by_name(c"libdav1d").is_some();
    }
    AVCodec::find_decoder(codec.codec_id()).is_some()
}

/// What `VideoDecoder.isConfigSupported` answers.
pub fn is_video_decoder_supported(codec: &str) -> bool {
    parse_video_codec(codec).is_some_and(video_decoder_available)
}

/// What `AudioDecoder.isConfigSupported` answers.
pub fn is_audio_decoder_supported(codec: &str, sample_rate: u32, channels: u32) -> bool {
    parse_audio_codec(codec).is_some_and(|parsed| {
        sample_rate > 0
            && (1..=8).contains(&channels)
            && AVCodec::find_decoder(parsed.codec_id()).is_some()
    })
}

/// Copies `bytes` into FFmpeg-owned extradata (the WebCodecs `description`).
fn set_extradata(parameters: &mut AVCodecParameters, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let padded = bytes.len() + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize;
    // SAFETY: the allocation is zeroed and `padded` bytes long; avcodec frees
    // it with the parameters. The copy stays inside the first `len` bytes.
    unsafe {
        let data = ffi::av_mallocz(padded).cast::<u8>();
        ensure!(!data.is_null(), "out of memory for codec description");
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        let raw = &mut *parameters.as_mut_ptr();
        raw.extradata = data;
        raw.extradata_size = i32::try_from(bytes.len())?;
    }
    Ok(())
}

/// Builds an AVPacket that owns a copy of `data`.
pub(crate) fn make_packet(data: &[u8], timestamp_us: i64, key: bool) -> Result<AVPacket> {
    ensure!(!data.is_empty(), "empty encoded chunk");
    let mut packet = AVPacket::new();
    // SAFETY: av_new_packet allocates `len` writable bytes (plus padding) into
    // `packet.data`, which we fill completely.
    unsafe {
        let status = ffi::av_new_packet(packet.as_mut_ptr(), i32::try_from(data.len())?);
        ensure!(status >= 0, "out of memory for encoded chunk");
        std::ptr::copy_nonoverlapping(data.as_ptr(), packet.data, data.len());
    }
    packet.set_pts(timestamp_us);
    packet.set_dts(timestamp_us);
    if key {
        packet.set_flags(ffi::AV_PKT_FLAG_KEY as i32);
    }
    Ok(packet)
}

// ---------------------------------------------------------------- video

/// `VideoDecoderConfig`, reduced to what decoding needs.
#[derive(Clone, Debug)]
pub struct VideoDecoderConfig {
    pub codec: String,
    pub coded_width: u32,
    pub coded_height: u32,
    /// avcC / hvcC / av1C bytes. Without it H.264 and H.265 chunks must be Annex B.
    pub description: Vec<u8>,
    pub optimize_for_latency: bool,
}

/// One `EncodedVideoChunk`.
#[derive(Clone, Debug)]
pub struct EncodedChunk {
    pub data: Vec<u8>,
    pub timestamp_us: i64,
    pub key: bool,
}

/// A decoded picture as packed RGBA8, ready for `new VideoFrame(...)`.
#[derive(Clone, Debug)]
pub struct DecodedVideoFrame {
    pub width: u32,
    pub height: u32,
    pub timestamp_us: i64,
    pub duration_us: Option<i64>,
    pub rgba: Vec<u8>,
}

pub struct VideoDecoderSession {
    decoder: VideoDecoder,
    next_timestamp: f64,
    needs_key_frame: bool,
}

impl VideoDecoderSession {
    pub fn new(config: &VideoDecoderConfig) -> Result<Self> {
        quiet_ffmpeg_logs();
        let codec = parse_video_codec(&config.codec)
            .ok_or_else(|| anyhow!("unsupported video codec {}", config.codec))?;
        ensure!(video_decoder_available(codec), "no FFmpeg decoder for {}", config.codec);
        let mut parameters = AVCodecParameters::new();
        // SAFETY: `parameters` owns a valid, freshly allocated AVCodecParameters.
        unsafe {
            let raw = &mut *parameters.as_mut_ptr();
            raw.codec_type = ffi::AVMEDIA_TYPE_VIDEO;
            raw.codec_id = codec.codec_id();
            raw.width = i32::try_from(config.coded_width)?;
            raw.height = i32::try_from(config.coded_height)?;
        }
        set_extradata(&mut parameters, &config.description)?;
        Ok(Self {
            decoder: VideoDecoder::new(&parameters, config.optimize_for_latency)?,
            next_timestamp: 0.0,
            needs_key_frame: true,
        })
    }

    /// Decodes one chunk. Returns the pictures that became ready (possibly none
    /// while the decoder reorders frames).
    pub fn decode(&mut self, chunk: &EncodedChunk) -> Result<Vec<DecodedVideoFrame>> {
        // WebCodecs: after configure() or flush() the first chunk must be a key chunk.
        if self.needs_key_frame {
            ensure!(chunk.key, "a key chunk is required after configure or flush");
            self.needs_key_frame = false;
        }
        let packet = make_packet(&chunk.data, chunk.timestamp_us, chunk.key)?;
        let mut out = Vec::new();
        self.drain(&mut out)?;
        self.decoder.send(Some(&packet))?;
        self.drain(&mut out)?;
        Ok(out)
    }

    /// Decodes everything still buffered, then resets for the next key chunk.
    pub fn flush(&mut self) -> Result<Vec<DecodedVideoFrame>> {
        let mut out = Vec::new();
        self.drain(&mut out)?;
        // A decoder that already saw the end of stream reports it again; that
        // only means there is nothing left to flush.
        let _ = self.decoder.send(None);
        self.drain(&mut out)?;
        self.reset();
        Ok(out)
    }

    /// Drops buffered pictures without returning them.
    pub fn reset(&mut self) {
        self.decoder.reset();
        self.next_timestamp = 0.0;
        self.needs_key_frame = true;
    }

    fn drain(&mut self, out: &mut Vec<DecodedVideoFrame>) -> Result<()> {
        loop {
            match self.decoder.receive()? {
                Decoded::Frame(frame) => {
                    let picture = self.decoder.frame(frame, 0, &mut self.next_timestamp)?;
                    let duration_us = (picture.duration > 0.0)
                        .then(|| (picture.duration * 1_000_000.0).round() as i64);
                    out.push(DecodedVideoFrame {
                        width: picture.image.width,
                        height: picture.image.height,
                        timestamp_us: (picture.timestamp * 1_000_000.0).round() as i64,
                        duration_us,
                        rgba: picture.image.rgba.clone(),
                    });
                }
                Decoded::NeedsPacket | Decoded::EndOfStream => return Ok(()),
            }
        }
    }
}

// ---------------------------------------------------------------- audio

/// `AudioDecoderConfig`.
#[derive(Clone, Debug)]
pub struct AudioDecoderConfig {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    /// AudioSpecificConfig (AAC), OpusHead, or Vorbis/FLAC headers.
    pub description: Vec<u8>,
}

/// Decoded sound as interleaved 32-bit float, the WebCodecs `"f32"` AudioData format.
#[derive(Clone, Debug)]
pub struct DecodedAudio {
    pub sample_rate: u32,
    pub channels: u32,
    pub frames: u32,
    pub timestamp_us: i64,
    pub samples: Vec<f32>,
}

pub struct AudioDecoderSession {
    codec: AVCodecContext,
    resampler: Option<(SwrContext, (i32, i32, i32))>,
    /// Where the next frame starts when FFmpeg gives it no timestamp.
    next_timestamp_us: i64,
}

impl AudioDecoderSession {
    pub fn new(config: &AudioDecoderConfig) -> Result<Self> {
        quiet_ffmpeg_logs();
        let kind = parse_audio_codec(&config.codec)
            .ok_or_else(|| anyhow!("unsupported audio codec {}", config.codec))?;
        let decoder = AVCodec::find_decoder(kind.codec_id())
            .ok_or_else(|| anyhow!("no FFmpeg decoder for {}", config.codec))?;
        ensure!(config.sample_rate > 0, "audio sample rate is required");
        ensure!((1..=8).contains(&config.channels), "unsupported channel count");
        let mut parameters = AVCodecParameters::new();
        // SAFETY: `parameters` owns a valid, freshly allocated AVCodecParameters;
        // `ch_layout` is a plain struct owned by it and the default-layout call
        // fills it for the given channel count.
        unsafe {
            let raw = &mut *parameters.as_mut_ptr();
            raw.codec_type = ffi::AVMEDIA_TYPE_AUDIO;
            raw.codec_id = kind.codec_id();
            raw.sample_rate = i32::try_from(config.sample_rate)?;
            ffi::av_channel_layout_default(&mut raw.ch_layout, config.channels as i32);
        }
        set_extradata(&mut parameters, &config.description)?;
        let mut codec = AVCodecContext::new(&decoder);
        codec.apply_codecpar(&parameters)?;
        codec.set_pkt_timebase(MICROSECONDS);
        codec.open(None)?;
        Ok(Self {
            codec,
            resampler: None,
            next_timestamp_us: 0,
        })
    }

    pub fn decode(&mut self, chunk: &EncodedChunk) -> Result<Vec<DecodedAudio>> {
        let packet = make_packet(&chunk.data, chunk.timestamp_us, true)?;
        self.next_timestamp_us = chunk.timestamp_us;
        let mut out = Vec::new();
        match self.codec.send_packet(Some(&packet)) {
            Ok(()) => {}
            Err(RsmpegError::DecoderFullError) => {
                // Take what is ready first, then retry once.
                self.drain(&mut out)?;
                self.codec.send_packet(Some(&packet))?;
            }
            Err(error) => return Err(error.into()),
        }
        self.drain(&mut out)?;
        Ok(out)
    }

    pub fn flush(&mut self) -> Result<Vec<DecodedAudio>> {
        let mut out = Vec::new();
        match self.codec.send_packet(None) {
            Ok(()) | Err(RsmpegError::DecoderFlushedError) => {}
            Err(error) => return Err(error.into()),
        }
        self.drain(&mut out)?;
        self.reset();
        Ok(out)
    }

    pub fn reset(&mut self) {
        self.codec.flush_buffers();
        self.next_timestamp_us = 0;
    }

    fn drain(&mut self, out: &mut Vec<DecodedAudio>) -> Result<()> {
        loop {
            let frame = match self.codec.receive_frame() {
                Ok(frame) => frame,
                Err(RsmpegError::DecoderDrainError | RsmpegError::DecoderFlushedError) => {
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            };
            let channels = frame.ch_layout.nb_channels;
            ensure!(channels > 0 && frame.sample_rate > 0, "audio frame has no format");
            let samples = self.convert(&frame)?;
            let frames = samples.len() / channels as usize;
            let timestamp_us = if frame.pts == ffi::AV_NOPTS_VALUE {
                self.next_timestamp_us
            } else {
                frame.pts
            };
            self.next_timestamp_us =
                timestamp_us + (frames as i64 * 1_000_000) / i64::from(frame.sample_rate);
            out.push(DecodedAudio {
                sample_rate: frame.sample_rate as u32,
                channels: channels as u32,
                frames: frames as u32,
                timestamp_us,
                samples,
            });
        }
    }

    /// Converts any FFmpeg sample layout to interleaved f32 at the same rate.
    fn convert(&mut self, frame: &AVFrame) -> Result<Vec<f32>> {
        let channels = frame.ch_layout.nb_channels;
        let key = (frame.format, frame.sample_rate, channels);
        if self.resampler.as_ref().is_none_or(|(_, current)| *current != key) {
            let out_layout = AVChannelLayout::from_nb_channels(channels);
            let mut context = SwrContext::new(
                &out_layout,
                ffi::AV_SAMPLE_FMT_FLT,
                frame.sample_rate,
                &frame.ch_layout,
                frame.format,
                frame.sample_rate,
            )?;
            context.init()?;
            self.resampler = Some((context, key));
        }
        let (resampler, _) = self.resampler.as_mut().expect("resampler");
        let in_count = frame.nb_samples;
        if in_count <= 0 || frame.extended_data.is_null() {
            return Ok(Vec::new());
        }
        let capacity = resampler.get_out_samples(in_count).max(in_count);
        let mut samples = vec![0.0_f32; capacity as usize * channels as usize];
        let mut out_plane = samples.as_mut_ptr().cast::<u8>();
        // SAFETY: the frame's planes hold `in_count` samples in its own format
        // and `samples` has room for `capacity` interleaved f32 frames.
        let written = unsafe {
            resampler.convert(
                &mut out_plane,
                capacity,
                frame.extended_data as *const *const u8,
                in_count,
            )?
        };
        samples.truncate(written.max(0) as usize * channels as usize);
        Ok(samples)
    }
}

// ---------------------------------------------------------------- image

/// A decoded still image.
#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// MIME type of the source bytes.
    pub mime: &'static str,
}

/// MIME types `ImageDecoder` accepts. GIF, WebP and APNG are decoded with all
/// their frames (see [`ImageSession`]).
pub fn is_image_type_supported(mime: &str) -> bool {
    aries_image::is_supported_image_mime(mime)
}

/// One opened image with every frame decoded, for `ImageDecoder`.
///
/// Frames are full-canvas composites (disposal and blend rules applied), so a
/// frame can be handed out in any order. Timestamps follow the delays declared
/// by the file, in microseconds; a still image has one frame at timestamp 0.
pub struct ImageSession {
    animated: aries_image::AnimatedImage,
    mime: &'static str,
}

impl ImageSession {
    pub fn open(bytes: &[u8]) -> Result<Self> {
        let animated = aries_image::decode_animated_image(bytes).map_err(|error| anyhow!("{error}"))?;
        ensure!(animated.width > 0 && animated.height > 0, "image has no pixels");
        let mime = image_mime(animated.format, animated.is_animated(), bytes);
        Ok(Self { animated, mime })
    }

    pub fn width(&self) -> u32 {
        self.animated.width
    }

    pub fn height(&self) -> u32 {
        self.animated.height
    }

    pub fn frame_count(&self) -> usize {
        self.animated.frames.len()
    }

    pub fn is_animated(&self) -> bool {
        self.animated.is_animated()
    }

    /// `ImageTrack.repetitionCount`: extra plays after the first; `None` = forever.
    pub fn repetition_count(&self) -> Option<u32> {
        self.animated.loops.repetition_count()
    }

    pub fn mime(&self) -> &'static str {
        self.mime
    }

    /// Start time of each frame in microseconds.
    pub fn timestamps_us(&self) -> Vec<u64> {
        self.animated.declared_timestamps_us()
    }

    /// Declared duration of each frame in microseconds.
    pub fn durations_us(&self) -> Vec<u64> {
        self.animated.frames.iter().map(|frame| u64::from(frame.duration_ms) * 1000).collect()
    }

    /// Composited RGBA of one frame, or `None` past the end.
    pub fn frame_rgba(&self, index: usize) -> Option<&[u8]> {
        self.animated.frames.get(index).map(|frame| frame.image.rgba.as_slice())
    }
}

fn image_mime(format: aries_image::RasterImageFormat, animated: bool, _bytes: &[u8]) -> &'static str {
    use aries_image::RasterImageFormat::{Avif, Bmp, Gif, Jpeg, Jxl, Png, WebP};
    match format {
        Png if animated => "image/apng",
        Png => "image/png",
        Jpeg => "image/jpeg",
        Gif => "image/gif",
        WebP => "image/webp",
        Bmp => "image/bmp",
        Avif => "image/avif",
        Jxl => "image/jxl",
    }
}

/// First frame of an image as RGBA.
pub fn decode_image(bytes: &[u8]) -> Result<DecodedImage> {
    use aries_image::RasterImageFormat;
    let decoded = aries_image::decode_raster_image(bytes).map_err(|error| anyhow!("{error}"))?;
    let mime = match decoded.metadata.format {
        RasterImageFormat::Png => "image/png",
        RasterImageFormat::Jpeg => "image/jpeg",
        RasterImageFormat::Gif => "image/gif",
        RasterImageFormat::WebP => "image/webp",
        RasterImageFormat::Bmp => "image/bmp",
        RasterImageFormat::Avif => "image/avif",
        RasterImageFormat::Jxl => "image/jxl",
    };
    if decoded.image.width == 0 || decoded.image.height == 0 {
        bail!("image has no pixels");
    }
    Ok(DecodedImage {
        width: decoded.image.width,
        height: decoded.image.height,
        rgba: decoded.image.rgba,
        mime,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_webcodecs_codec_strings() {
        assert_eq!(parse_video_codec("avc1.64001f"), Some(VideoCodec::H264));
        assert_eq!(parse_video_codec("vp8"), Some(VideoCodec::Vp8));
        assert_eq!(parse_video_codec("vp09.00.10.08"), Some(VideoCodec::Vp9));
        assert_eq!(parse_video_codec("av01.0.04M.08"), Some(VideoCodec::Av1));
        assert_eq!(parse_video_codec("vp9"), None);
        assert_eq!(parse_audio_codec("mp4a.40.2"), Some(AudioCodec::Aac));
        assert_eq!(parse_audio_codec("opus"), Some(AudioCodec::Opus));
        assert_eq!(parse_audio_codec("nope"), None);
    }

    #[test]
    fn image_session_reports_frames_and_timestamps() {
        let mut gif = b"GIF89a\x01\0\x01\0\x80\x00\0".to_vec();
        gif.extend_from_slice(&[255, 0, 0, 0, 255, 0]);
        gif.extend_from_slice(b"!\xff\x0bNETSCAPE2.0\x03\x01\x02\x00\x00");
        for (delay, data) in [(20_u8, [0x44_u8, 0x01]), (30, [0x4c, 0x01])] {
            gif.extend_from_slice(&[0x21, 0xf9, 0x04, 0x00, delay, 0, 0, 0]);
            gif.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
            gif.extend_from_slice(&[0x02, 0x02, data[0], data[1], 0x00]);
        }
        gif.push(0x3b);
        let session = ImageSession::open(&gif).unwrap();
        assert!(session.is_animated());
        assert_eq!(session.frame_count(), 2);
        assert_eq!(session.mime(), "image/gif");
        assert_eq!(session.repetition_count(), Some(1)); // loop count 2 = one extra play
        assert_eq!(session.timestamps_us(), vec![0, 200_000]);
        assert_eq!(session.durations_us(), vec![200_000, 300_000]);
        assert_eq!(session.frame_rgba(1), Some(&[0, 255, 0, 255][..]));
        assert!(session.frame_rgba(2).is_none());
        assert!(is_image_type_supported("image/apng"));
        assert!(is_image_type_supported("image/jxl"));
    }

    #[test]
    fn decodes_pcm_chunks_to_float() {
        let mut decoder = AudioDecoderSession::new(&AudioDecoderConfig {
            codec: "pcm-s16".into(),
            sample_rate: 8000,
            channels: 1,
            description: Vec::new(),
        })
        .unwrap();
        let data: Vec<u8> = [0_i16, 16384, -16384, 0]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let chunk = EncodedChunk { data, timestamp_us: 1000, key: true };
        let mut audio = decoder.decode(&chunk).unwrap();
        audio.extend(decoder.flush().unwrap());
        let samples: Vec<f32> = audio.iter().flat_map(|a| a.samples.iter().copied()).collect();
        assert_eq!(samples.len(), 4);
        assert!((samples[1] - 0.5).abs() < 0.01 && (samples[2] + 0.5).abs() < 0.01);
        assert_eq!(audio[0].timestamp_us, 1000);
    }
}
