//! Encoding side of the WebCodecs API (`VideoEncoder`, `AudioEncoder`) and the
//! raw encoders that `MediaRecorder` (recorder.rs) muxes.
//!
//! The static FFmpeg that Aries ships has no encoders turned on yet. These
//! sessions look encoders up by name (libvpx, libx264, libopus, aac, ...), so
//! they report "unsupported" and fail with a clear error until
//! `scripts/build_ffmpeg.sh` enables them (see the W7 report for the exact
//! flags). Nothing here pretends to encode when the encoder is absent.
//!
//! Timestamps are microseconds, like WebCodecs.

use anyhow::{Result, anyhow, bail, ensure};
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVPacket};
use rsmpeg::avutil::{AVAudioFifo, AVChannelLayout, AVDictionary, AVFrame, ra};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rsmpeg::swresample::SwrContext;
use rsmpeg::swscale::SwsContext;

use crate::codecs_api::{AudioCodec, VideoCodec, parse_audio_codec, parse_video_codec};
use crate::demux::{quiet_ffmpeg_logs, rescale};
use crate::video_decoder::MICROSECONDS;

// ---------------------------------------------------------------- lookup

/// FFmpeg encoders to try for each video codec, best first.
fn video_encoder_names(codec: VideoCodec) -> &'static [&'static std::ffi::CStr] {
    match codec {
        VideoCodec::H264 => &[c"libx264", c"libopenh264"],
        VideoCodec::Hevc => &[c"libx265"],
        VideoCodec::Vp8 => &[c"libvpx"],
        VideoCodec::Vp9 => &[c"libvpx-vp9"],
        VideoCodec::Av1 => &[c"libsvtav1", c"libaom-av1", c"librav1e"],
    }
}

/// FFmpeg encoders to try for each audio codec, best first.
fn audio_encoder_names(codec: AudioCodec) -> &'static [&'static std::ffi::CStr] {
    match codec {
        AudioCodec::Opus => &[c"libopus", c"opus"],
        AudioCodec::Aac => &[c"aac"],
        AudioCodec::Vorbis => &[c"libvorbis", c"vorbis"],
        AudioCodec::Flac => &[c"flac"],
        AudioCodec::Mp3 => &[c"libmp3lame"],
        _ => &[],
    }
}

fn find_video_encoder(codec: VideoCodec) -> Option<rsmpeg::avcodec::AVCodecRef<'static>> {
    video_encoder_names(codec)
        .iter()
        .find_map(|name| AVCodec::find_encoder_by_name(name))
}

fn find_audio_encoder(codec: AudioCodec) -> Option<rsmpeg::avcodec::AVCodecRef<'static>> {
    audio_encoder_names(codec)
        .iter()
        .find_map(|name| AVCodec::find_encoder_by_name(name))
}

/// What `VideoEncoder.isConfigSupported` answers.
pub fn is_video_encoder_supported(codec: &str, width: u32, height: u32) -> bool {
    let Some(parsed) = parse_video_codec(codec) else {
        return false;
    };
    let even_needed = matches!(parsed, VideoCodec::H264 | VideoCodec::Hevc);
    width > 0
        && height > 0
        && width <= 8192
        && height <= 8192
        && !(even_needed && (width % 2 == 1 || height % 2 == 1))
        && find_video_encoder(parsed).is_some()
}

/// What `AudioEncoder.isConfigSupported` answers.
pub fn is_audio_encoder_supported(codec: &str, sample_rate: u32, channels: u32) -> bool {
    let Some(parsed) = parse_audio_codec(codec) else {
        return false;
    };
    if sample_rate == 0 || !(1..=8).contains(&channels) {
        return false;
    }
    find_audio_encoder(parsed).is_some_and(|encoder| {
        encoder
            .supported_samplerates()
            .is_none_or(|rates| rates.contains(&(sample_rate as i32)))
    })
}

fn drain_packets(codec: &mut AVCodecContext, out: &mut Vec<AVPacket>) -> Result<()> {
    loop {
        match codec.receive_packet() {
            Ok(packet) => out.push(packet),
            Err(RsmpegError::EncoderDrainError | RsmpegError::EncoderFlushedError) => {
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn packet_bytes(packet: &AVPacket) -> Vec<u8> {
    if packet.data.is_null() || packet.size <= 0 {
        return Vec::new();
    }
    // SAFETY: FFmpeg guarantees `data` points at `size` readable bytes.
    unsafe { std::slice::from_raw_parts(packet.data, packet.size as usize) }.to_vec()
}

fn extradata_bytes(codec: &AVCodecContext) -> Vec<u8> {
    if codec.extradata.is_null() || codec.extradata_size <= 0 {
        return Vec::new();
    }
    // SAFETY: `extradata` holds `extradata_size` bytes owned by the context.
    unsafe { std::slice::from_raw_parts(codec.extradata, codec.extradata_size as usize) }.to_vec()
}

// ---------------------------------------------------------------- video (raw)

/// An opened FFmpeg video encoder that takes RGBA pictures.
pub(crate) struct RawVideoEncoder {
    codec: AVCodecContext,
    scaler: SwsContext,
    width: u32,
    height: u32,
}

impl RawVideoEncoder {
    pub(crate) fn new(
        kind: VideoCodec,
        width: u32,
        height: u32,
        bitrate: Option<u64>,
        framerate: f64,
        realtime: bool,
        global_header: bool,
    ) -> Result<Self> {
        quiet_ffmpeg_logs();
        ensure!(width > 0 && height > 0, "video size must not be zero");
        if matches!(kind, VideoCodec::H264 | VideoCodec::Hevc) {
            ensure!(width % 2 == 0 && height % 2 == 0, "H.264 and H.265 need an even size");
        }
        let encoder = find_video_encoder(kind).ok_or_else(|| {
            anyhow!("this FFmpeg build has no {kind:?} encoder (see build_ffmpeg.sh)")
        })?;
        let fps = if framerate.is_finite() && framerate >= 1.0 { framerate } else { 30.0 };
        let fps_rational = ra((fps * 1000.0).round() as i32, 1000);
        let mut codec = AVCodecContext::new(&encoder);
        codec.set_width(i32::try_from(width)?);
        codec.set_height(i32::try_from(height)?);
        codec.set_pix_fmt(ffi::AV_PIX_FMT_YUV420P);
        codec.set_time_base(MICROSECONDS);
        codec.set_framerate(fps_rational);
        codec.set_gop_size((fps * 2.0).round() as i32);
        codec.set_max_b_frames(0);
        let default_bitrate = (u64::from(width) * u64::from(height) * fps as u64 / 10).max(150_000);
        codec.set_bit_rate(i64::try_from(bitrate.unwrap_or(default_bitrate))?);
        if global_header {
            let flags = codec.flags | ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            codec.set_flags(flags);
        }
        let mut options = encoder_options(encoder.name().to_bytes(), realtime);
        codec.open(options.take())?;
        let scaler = SwsContext::for_frames().ok_or_else(|| anyhow!("allocate video scaler"))?;
        Ok(Self { codec, scaler, width, height })
    }

    /// Encodes one RGBA picture (scaled to the configured size when it differs).
    pub(crate) fn encode(
        &mut self,
        rgba: &[u8],
        source_width: u32,
        source_height: u32,
        timestamp_us: i64,
        duration_us: Option<i64>,
        force_key: bool,
    ) -> Result<Vec<AVPacket>> {
        let mut frame = self.convert(rgba, source_width, source_height)?;
        frame.set_pts(timestamp_us);
        // SAFETY: `frame` owns a valid AVFrame; `duration` is a plain field.
        unsafe {
            (*frame.as_mut_ptr()).duration = duration_us.unwrap_or(0);
        }
        if force_key {
            frame.set_pict_type(ffi::AV_PICTURE_TYPE_I);
        }
        let mut out = Vec::new();
        drain_packets(&mut self.codec, &mut out)?;
        self.codec.send_frame(Some(&frame))?;
        drain_packets(&mut self.codec, &mut out)?;
        Ok(out)
    }

    /// Ends the stream and returns the packets still inside the encoder. The
    /// encoder cannot take more pictures afterwards.
    pub(crate) fn flush(&mut self) -> Result<Vec<AVPacket>> {
        let mut out = Vec::new();
        match self.codec.send_frame(None) {
            Ok(()) | Err(RsmpegError::EncoderFlushedError) => {}
            Err(error) => return Err(error.into()),
        }
        drain_packets(&mut self.codec, &mut out)?;
        Ok(out)
    }

    pub(crate) fn parameters(&self) -> AVCodecParameters {
        self.codec.extract_codecpar()
    }

    pub(crate) fn extradata(&self) -> Vec<u8> {
        extradata_bytes(&self.codec)
    }

    fn convert(&mut self, rgba: &[u8], width: u32, height: u32) -> Result<AVFrame> {
        ensure!(width > 0 && height > 0, "picture has no pixels");
        let row_bytes = width as usize * 4;
        ensure!(rgba.len() >= row_bytes * height as usize, "picture buffer is too small");
        let mut source = AVFrame::new();
        source.set_width(i32::try_from(width)?);
        source.set_height(i32::try_from(height)?);
        source.set_format(ffi::AV_PIX_FMT_RGBA);
        source.set_colorspace(ffi::AVCOL_SPC_RGB);
        source.set_color_range(ffi::AVCOL_RANGE_JPEG);
        source.alloc_buffer()?;
        let stride = source.linesize[0] as usize;
        for row in 0..height as usize {
            // SAFETY: the plane holds `height` rows of `stride >= row_bytes`
            // bytes and `rgba` was checked to hold `height` packed rows.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    rgba.as_ptr().add(row * row_bytes),
                    source.data[0].add(row * stride),
                    row_bytes,
                );
            }
        }
        let mut target = AVFrame::new();
        target.set_width(i32::try_from(self.width)?);
        target.set_height(i32::try_from(self.height)?);
        target.set_format(ffi::AV_PIX_FMT_YUV420P);
        target.set_colorspace(ffi::AVCOL_SPC_BT709);
        target.set_color_range(ffi::AVCOL_RANGE_MPEG);
        self.scaler.convert_frame(&source, &mut target)?;
        Ok(target)
    }
}

/// Speed-over-size settings for each encoder, matching what live capture needs.
fn encoder_options(name: &[u8], realtime: bool) -> Option<AVDictionary> {
    let mut options = None::<AVDictionary>;
    let mut set = |key: &std::ffi::CStr, value: &std::ffi::CStr| {
        options = Some(match options.take() {
            Some(current) => current.set(key, value, 0),
            None => AVDictionary::new(key, value, 0),
        });
    };
    match name {
        b"libx264" | b"libx265" => {
            set(c"preset", if realtime { c"ultrafast" } else { c"veryfast" });
            if realtime {
                set(c"tune", c"zerolatency");
            }
        }
        b"libvpx" | b"libvpx-vp9" => {
            set(c"deadline", if realtime { c"realtime" } else { c"good" });
            set(c"cpu-used", if realtime { c"8" } else { c"4" });
            if realtime {
                set(c"lag-in-frames", c"0");
            }
            if name == b"libvpx-vp9" {
                set(c"row-mt", c"1");
            }
        }
        b"libsvtav1" => set(c"preset", if realtime { c"10" } else { c"8" }),
        b"libaom-av1" => {
            set(c"cpu-used", if realtime { c"8" } else { c"6" });
            set(c"usage", if realtime { c"realtime" } else { c"good" });
        }
        _ => {}
    }
    options
}

// ---------------------------------------------------------------- H.264 Annex B -> avcC

/// Splits an Annex B stream into NAL units without their start codes.
fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        if data[index] == 0 && data[index + 1] == 0 && data[index + 2] == 1 {
            starts.push(index + 3);
            index += 3;
        } else {
            index += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (position, &start) in starts.iter().enumerate() {
        let mut end = starts.get(position + 1).map_or(data.len(), |next| next - 3);
        // A 4-byte start code leaves one zero at the end of the previous unit.
        while end > start && data[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            units.push(&data[start..end]);
        }
    }
    units
}

/// Re-frames an Annex B access unit as length-prefixed NAL units (avcC samples).
fn annex_b_to_length_prefixed(data: &[u8]) -> Vec<u8> {
    if !(data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])) {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len() + 16);
    for unit in split_annex_b(data) {
        out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        out.extend_from_slice(unit);
    }
    out
}

/// Builds an `AVCDecoderConfigurationRecord` from Annex B SPS/PPS (or passes an
/// existing avcC record through). This is the `description` WebCodecs wants.
fn avcc_description(extradata: &[u8]) -> Option<Vec<u8>> {
    if extradata.first() == Some(&1) {
        return Some(extradata.to_vec());
    }
    let units = split_annex_b(extradata);
    let sps: Vec<&[u8]> = units.iter().copied().filter(|u| u[0] & 0x1f == 7).collect();
    let pps: Vec<&[u8]> = units.iter().copied().filter(|u| u[0] & 0x1f == 8).collect();
    let first = sps.first()?;
    if first.len() < 4 || pps.is_empty() {
        return None;
    }
    let mut record = vec![1, first[1], first[2], first[3], 0xff, 0xe0 | sps.len() as u8];
    for unit in &sps {
        record.extend_from_slice(&(unit.len() as u16).to_be_bytes());
        record.extend_from_slice(unit);
    }
    record.push(pps.len() as u8);
    for unit in &pps {
        record.extend_from_slice(&(unit.len() as u16).to_be_bytes());
        record.extend_from_slice(unit);
    }
    Some(record)
}

// ---------------------------------------------------------------- VideoEncoder session

/// `VideoEncoderConfig`, reduced to what encoding needs.
#[derive(Clone, Debug)]
pub struct VideoEncoderConfig {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub bitrate: Option<u64>,
    pub framerate: Option<f64>,
    /// `latencyMode: "realtime"`.
    pub realtime: bool,
    /// `avc: { format: "annexb" }`. The default (`"avc"`) gives length-prefixed
    /// chunks plus an avcC description. H.265 is always Annex B without a
    /// description (hvcC is not built yet).
    pub avc_annex_b: bool,
}

/// One `EncodedVideoChunk` plus, for the first chunk after configure,
/// `decoderConfig.description`.
#[derive(Clone, Debug)]
pub struct EncodedVideoOutput {
    pub data: Vec<u8>,
    pub timestamp_us: i64,
    pub duration_us: Option<i64>,
    pub key: bool,
    pub description: Option<Vec<u8>>,
}

pub struct VideoEncoderSession {
    config: VideoEncoderConfig,
    kind: VideoCodec,
    raw: RawVideoEncoder,
    length_prefixed_h264: bool,
    description_sent: bool,
}

impl VideoEncoderSession {
    pub fn new(config: &VideoEncoderConfig) -> Result<Self> {
        let kind = parse_video_codec(&config.codec)
            .ok_or_else(|| anyhow!("unsupported video codec {}", config.codec))?;
        let length_prefixed_h264 = kind == VideoCodec::H264 && !config.avc_annex_b;
        let raw = Self::open(config, kind, length_prefixed_h264)?;
        Ok(Self {
            config: config.clone(),
            kind,
            raw,
            length_prefixed_h264,
            description_sent: false,
        })
    }

    fn open(config: &VideoEncoderConfig, kind: VideoCodec, header: bool) -> Result<RawVideoEncoder> {
        RawVideoEncoder::new(
            kind,
            config.width,
            config.height,
            config.bitrate,
            config.framerate.unwrap_or(30.0),
            config.realtime,
            header,
        )
    }

    /// Encodes one picture (packed RGBA8).
    pub fn encode(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        timestamp_us: i64,
        duration_us: Option<i64>,
        key_frame: bool,
    ) -> Result<Vec<EncodedVideoOutput>> {
        let packets = self
            .raw
            .encode(rgba, width, height, timestamp_us, duration_us, key_frame)?;
        Ok(self.outputs(packets))
    }

    /// Emits everything buffered, then restarts the encoder for new pictures
    /// (the next picture starts a new key chunk, as in WebCodecs).
    pub fn flush(&mut self) -> Result<Vec<EncodedVideoOutput>> {
        let packets = self.raw.flush()?;
        let out = self.outputs(packets);
        self.reset()?;
        Ok(out)
    }

    /// Drops buffered pictures and starts a fresh stream.
    pub fn reset(&mut self) -> Result<()> {
        self.raw = Self::open(&self.config, self.kind, self.length_prefixed_h264)?;
        self.description_sent = false;
        Ok(())
    }

    fn outputs(&mut self, packets: Vec<AVPacket>) -> Vec<EncodedVideoOutput> {
        packets
            .into_iter()
            .map(|packet| {
                let mut data = packet_bytes(&packet);
                let mut description = None;
                if self.length_prefixed_h264 {
                    data = annex_b_to_length_prefixed(&data);
                    if !self.description_sent {
                        description = avcc_description(&self.raw.extradata());
                    }
                }
                self.description_sent = true;
                EncodedVideoOutput {
                    data,
                    timestamp_us: packet.pts,
                    duration_us: (packet.duration > 0).then_some(packet.duration),
                    key: packet.flags & ffi::AV_PKT_FLAG_KEY as i32 != 0,
                    description,
                }
            })
            .collect()
    }
}

// ---------------------------------------------------------------- audio (raw)

/// An opened FFmpeg audio encoder that takes interleaved f32 samples.
pub(crate) struct RawAudioEncoder {
    codec: AVCodecContext,
    fifo: AVAudioFifo,
    resampler: Option<(SwrContext, (u32, u32))>,
    sample_rate: u32,
    channels: u32,
    chunk: i32,
    variable_frame_size: bool,
    /// Next presentation time in samples at the encoder rate.
    next_pts: Option<i64>,
}

impl RawAudioEncoder {
    pub(crate) fn new(kind: AudioCodec, sample_rate: u32, channels: u32, bitrate: Option<u64>) -> Result<Self> {
        quiet_ffmpeg_logs();
        ensure!(sample_rate > 0 && (1..=8).contains(&channels), "unsupported audio format");
        let encoder = find_audio_encoder(kind).ok_or_else(|| {
            anyhow!("this FFmpeg build has no {kind:?} encoder (see build_ffmpeg.sh)")
        })?;
        if let Some(rates) = encoder.supported_samplerates() {
            ensure!(
                rates.contains(&(sample_rate as i32)),
                "{kind:?} cannot encode at {sample_rate} Hz"
            );
        }
        let format = encoder
            .sample_fmts()
            .and_then(|formats| {
                formats
                    .iter()
                    .copied()
                    .find(|format| *format == ffi::AV_SAMPLE_FMT_FLTP)
                    .or_else(|| {
                        formats.iter().copied().find(|format| *format == ffi::AV_SAMPLE_FMT_FLT)
                    })
                    .or_else(|| formats.first().copied())
            })
            .unwrap_or(ffi::AV_SAMPLE_FMT_FLTP);
        let mut codec = AVCodecContext::new(&encoder);
        codec.set_sample_rate(sample_rate as i32);
        codec.set_ch_layout(AVChannelLayout::from_nb_channels(channels as i32).into_inner());
        codec.set_sample_fmt(format);
        codec.set_time_base(ra(1, sample_rate as i32));
        codec.set_bit_rate(i64::try_from(
            bitrate.unwrap_or(if kind == AudioCodec::Flac { 0 } else { 48_000 * u64::from(channels) }),
        )?);
        // AAC, Opus and Vorbis keep their setup bytes in extradata (WebCodecs
        // `description`); the muxers need them too.
        let flags = codec.flags | ffi::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        codec.set_flags(flags);
        // FFmpeg's own Opus and Vorbis encoders are marked experimental.
        codec.set_strict_std_compliance(ffi::FF_COMPLIANCE_EXPERIMENTAL);
        codec.open(None)?;
        let variable_frame_size = codec.frame_size <= 0
            || codec.codec().capabilities & ffi::AV_CODEC_CAP_VARIABLE_FRAME_SIZE as i32 != 0;
        let chunk = if codec.frame_size > 0 { codec.frame_size } else { 1024 };
        let fifo = AVAudioFifo::new(codec.sample_fmt, channels as i32, chunk * 4);
        Ok(Self {
            codec,
            fifo,
            resampler: None,
            sample_rate,
            channels,
            chunk,
            variable_frame_size,
            next_pts: None,
        })
    }

    /// Feeds interleaved f32 samples that start at `timestamp_us`.
    pub(crate) fn push(
        &mut self,
        samples: &[f32],
        rate: u32,
        channels: u32,
        timestamp_us: i64,
    ) -> Result<Vec<AVPacket>> {
        ensure!(channels > 0 && samples.len() % channels as usize == 0, "bad audio buffer");
        let count = samples.len() / channels as usize;
        let mut out = Vec::new();
        if count == 0 {
            return Ok(out);
        }
        self.next_pts.get_or_insert_with(|| {
            rescale(timestamp_us, MICROSECONDS, ra(1, self.sample_rate as i32))
        });
        if self.resampler.as_ref().is_none_or(|(_, key)| *key != (rate, channels)) {
            let mut resampler = SwrContext::new(
                &self.codec.ch_layout,
                self.codec.sample_fmt,
                self.codec.sample_rate,
                &AVChannelLayout::from_nb_channels(channels as i32),
                ffi::AV_SAMPLE_FMT_FLT,
                rate as i32,
            )?;
            resampler.init()?;
            self.resampler = Some((resampler, (rate, channels)));
        }
        let mut input = AVFrame::new();
        input.set_format(ffi::AV_SAMPLE_FMT_FLT);
        input.set_nb_samples(i32::try_from(count)?);
        input.set_sample_rate(rate as i32);
        input.set_ch_layout(AVChannelLayout::from_nb_channels(channels as i32).into_inner());
        input.alloc_buffer()?;
        // SAFETY: the interleaved plane holds `count * channels` f32 values.
        unsafe {
            std::ptr::copy_nonoverlapping(
                samples.as_ptr().cast::<u8>(),
                input.data[0],
                std::mem::size_of_val(samples),
            );
        }
        self.resample_into_fifo(Some(&input))?;
        self.encode_ready(false, &mut out)?;
        Ok(out)
    }

    /// Encodes what is left (padding the last frame with silence when the
    /// encoder needs fixed-size frames) and ends the stream.
    pub(crate) fn flush(&mut self) -> Result<Vec<AVPacket>> {
        let mut out = Vec::new();
        self.resample_into_fifo(None)?;
        self.encode_ready(true, &mut out)?;
        match self.codec.send_frame(None) {
            Ok(()) | Err(RsmpegError::EncoderFlushedError) => {}
            Err(error) => return Err(error.into()),
        }
        drain_packets(&mut self.codec, &mut out)?;
        Ok(out)
    }

    pub(crate) fn parameters(&self) -> AVCodecParameters {
        self.codec.extract_codecpar()
    }

    pub(crate) fn extradata(&self) -> Vec<u8> {
        extradata_bytes(&self.codec)
    }

    pub(crate) fn time_base(&self) -> ffi::AVRational {
        ra(1, self.sample_rate as i32)
    }

    /// Converts the sample position of a packet to microseconds.
    pub(crate) fn micros(&self, samples: i64) -> i64 {
        rescale(samples, self.time_base(), MICROSECONDS)
    }

    fn resample_into_fifo(&mut self, input: Option<&AVFrame>) -> Result<()> {
        let Some((resampler, _)) = self.resampler.as_mut() else {
            return Ok(());
        };
        let in_count = input.map_or(0, |frame| frame.nb_samples);
        // Room for the converted samples plus whatever the resampler held back.
        let capacity = resampler.get_out_samples(in_count).max(in_count) + self.chunk;
        let mut converted = AVFrame::new();
        converted.set_format(self.codec.sample_fmt);
        converted.set_sample_rate(self.codec.sample_rate);
        converted.set_ch_layout(AVChannelLayout::from_nb_channels(self.channels as i32).into_inner());
        converted.set_nb_samples(capacity);
        converted.alloc_buffer()?;
        // SAFETY: `converted` has `capacity` samples per plane; the input
        // frame's planes hold `in_count` interleaved f32 samples (or none).
        let written = unsafe {
            let source = input.map_or(std::ptr::null(), |frame| {
                frame.extended_data as *const *const u8
            });
            resampler.convert(converted.extended_data, capacity, source, in_count)?
        };
        if written > 0 {
            // SAFETY: the first `written` samples of each plane are initialized.
            unsafe {
                self.fifo
                    .write(converted.extended_data as *const *mut u8, written)?;
            }
        }
        Ok(())
    }

    fn encode_ready(&mut self, flush: bool, out: &mut Vec<AVPacket>) -> Result<()> {
        loop {
            let available = self.fifo.size();
            let take = if available >= self.chunk {
                self.chunk
            } else if flush && available > 0 {
                available
            } else {
                return Ok(());
            };
            let mut frame = AVFrame::new();
            frame.set_format(self.codec.sample_fmt);
            frame.set_sample_rate(self.codec.sample_rate);
            frame.set_ch_layout(AVChannelLayout::from_nb_channels(self.channels as i32).into_inner());
            frame.set_nb_samples(self.chunk);
            frame.alloc_buffer()?;
            // SAFETY: the frame has room for `chunk >= take` samples per plane.
            unsafe {
                self.fifo.read(frame.extended_data as *const *mut u8, take)?;
            }
            if take < self.chunk {
                if self.variable_frame_size {
                    frame.set_nb_samples(take);
                } else {
                    // SAFETY: fills the unused tail of each plane inside the allocation.
                    unsafe {
                        ffi::av_samples_set_silence(
                            frame.extended_data,
                            take,
                            self.chunk - take,
                            self.channels as i32,
                            self.codec.sample_fmt,
                        );
                    }
                }
            }
            let pts = self.next_pts.unwrap_or(0);
            frame.set_pts(pts);
            self.next_pts = Some(pts + i64::from(take));
            self.codec.send_frame(Some(&frame))?;
            drain_packets(&mut self.codec, out)?;
        }
    }
}

// ---------------------------------------------------------------- AudioEncoder session

/// `AudioEncoderConfig`, reduced to what encoding needs.
#[derive(Clone, Debug)]
pub struct AudioEncoderConfig {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bitrate: Option<u64>,
}

/// One `EncodedAudioChunk` plus, for the first chunk after configure,
/// `decoderConfig.description`.
#[derive(Clone, Debug)]
pub struct EncodedAudioOutput {
    pub data: Vec<u8>,
    pub timestamp_us: i64,
    pub duration_us: Option<i64>,
    pub description: Option<Vec<u8>>,
}

pub struct AudioEncoderSession {
    config: AudioEncoderConfig,
    kind: AudioCodec,
    raw: RawAudioEncoder,
    description_sent: bool,
}

impl AudioEncoderSession {
    pub fn new(config: &AudioEncoderConfig) -> Result<Self> {
        let kind = parse_audio_codec(&config.codec)
            .ok_or_else(|| anyhow!("unsupported audio codec {}", config.codec))?;
        if audio_encoder_names(kind).is_empty() {
            bail!("{} cannot be encoded", config.codec);
        }
        Ok(Self {
            config: config.clone(),
            kind,
            raw: RawAudioEncoder::new(kind, config.sample_rate, config.channels, config.bitrate)?,
            description_sent: false,
        })
    }

    /// Encodes interleaved f32 samples that start at `timestamp_us`.
    pub fn encode(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        channels: u32,
        timestamp_us: i64,
    ) -> Result<Vec<EncodedAudioOutput>> {
        let packets = self.raw.push(samples, sample_rate, channels, timestamp_us)?;
        Ok(self.outputs(packets))
    }

    pub fn flush(&mut self) -> Result<Vec<EncodedAudioOutput>> {
        let packets = self.raw.flush()?;
        let out = self.outputs(packets);
        self.reset()?;
        Ok(out)
    }

    pub fn reset(&mut self) -> Result<()> {
        self.raw = RawAudioEncoder::new(
            self.kind,
            self.config.sample_rate,
            self.config.channels,
            self.config.bitrate,
        )?;
        self.description_sent = false;
        Ok(())
    }

    fn outputs(&mut self, packets: Vec<AVPacket>) -> Vec<EncodedAudioOutput> {
        packets
            .into_iter()
            .map(|packet| {
                let description = if self.description_sent {
                    None
                } else {
                    Some(self.raw.extradata()).filter(|bytes| !bytes.is_empty())
                };
                self.description_sent = true;
                EncodedAudioOutput {
                    data: packet_bytes(&packet),
                    timestamp_us: self.raw.micros(packet.pts),
                    duration_us: (packet.duration > 0).then(|| self.raw.micros(packet.duration)),
                    description,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_an_avcc_record_from_annex_b_parameter_sets() {
        let annex_b = [
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0xac, 0, 0, 0, 1, 0x68, 0xee, 0x3c, 0x80,
        ];
        let record = avcc_description(&annex_b).unwrap();
        assert_eq!(&record[..6], &[1, 0x64, 0x00, 0x1f, 0xff, 0xe1]);
        assert_eq!(&record[6..8], &[0, 5]);
        assert_eq!(record[13], 1);
    }

    #[test]
    fn reframes_annex_b_access_units() {
        let annex_b = [0, 0, 0, 1, 0x65, 1, 2, 0, 0, 1, 0x41, 9];
        let framed = annex_b_to_length_prefixed(&annex_b);
        assert_eq!(framed, [0, 0, 0, 3, 0x65, 1, 2, 0, 0, 0, 2, 0x41, 9]);
    }

    #[test]
    fn reports_missing_encoders_instead_of_pretending() {
        // Holds whether or not the build has libvpx: a bogus codec never passes.
        assert!(!is_video_encoder_supported("vp9", 64, 64));
        assert!(!is_audio_encoder_supported("opus", 0, 2));
    }
}
