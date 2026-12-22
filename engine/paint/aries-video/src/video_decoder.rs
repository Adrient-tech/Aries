//! Video decoding for every web codec Aries ships: H.264, H.265, VP8, VP9
//! and AV1. Hardware decoding goes through VA-API when the GPU supports the
//! stream; anything else falls back to FFmpeg's software decoders (dav1d for
//! AV1). Set `ARIES_HW_DECODE=0` to force software decoding.

use anyhow::{Result, anyhow, ensure};
use aries_gpu_layer::{DynamicRangeLimit, HdrInfo, RangeLimitHandle, ToneMap, ToneMapper};
use aries_image::RgbaImage;
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVCodecParameters, AVCodecRef, AVPacket};
use rsmpeg::avutil::{AVFrame, AVHWDeviceContext};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rsmpeg::swscale::SwsContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The largest picture the page displays, shared between the page thread
/// (writer) and one decoder (reader). A software decoder converts frames
/// straight to a smaller size when the video box is much smaller than the
/// stream, so a 480 px box converts 0.4 MP instead of 2 MP per frame. Zero
/// means no limit: frames keep their full size.
#[derive(Clone, Debug, Default)]
pub struct OutputLimit(Arc<AtomicU64>, RangeLimitHandle);

impl OutputLimit {
    /// The element's CSS `dynamic-range-limit` (HDR video only).
    pub fn set_range_limit(&self, limit: aries_gpu_layer::DynamicRangeLimit) {
        self.1.set(limit);
    }

    pub(crate) fn range_limit(&self) -> aries_gpu_layer::DynamicRangeLimit {
        self.1.get()
    }

    /// Sets the displayed size in device pixels. `(0, 0)` removes the limit.
    pub fn set(&self, width: u32, height: u32) {
        self.0
            .store(u64::from(width) << 32 | u64::from(height), Ordering::Relaxed);
    }

    pub(crate) fn get(&self) -> Option<(u32, u32)> {
        let packed = self.0.load(Ordering::Relaxed);
        let (width, height) = ((packed >> 32) as u32, packed as u32);
        (width > 0 && height > 0).then_some((width, height))
    }

    /// The converted size for a `source` picture, or `None` to keep it whole.
    /// A shrink of less than a quarter per side is not worth a second size,
    /// and the result never drops below the displayed size on either axis.
    fn target(&self, source: (u32, u32)) -> Option<(u32, u32)> {
        let (limit_width, limit_height) = self.get()?;
        let scale = (f64::from(limit_width) / f64::from(source.0.max(1)))
            .max(f64::from(limit_height) / f64::from(source.1.max(1)));
        if !scale.is_finite() || scale >= 0.75 {
            return None;
        }
        let even = |value: f64| ((value.ceil() as u32).max(2) + 1) & !1;
        Some((
            even(f64::from(source.0) * scale),
            even(f64::from(source.1) * scale),
        ))
    }
}

pub(super) const MICROSECONDS: ffi::AVRational = ffi::AVRational {
    num: 1,
    den: 1_000_000,
};
/// Largest stream the decoders accept: 8K UHD (7680x4320) with headroom.
/// The old 4096x2304 cap made every 8K stream fail with "unsupported video
/// dimensions", so players never got a picture above 4K.
const MAX_FRAME_PIXELS: i64 = 8192 * 4608;
/// Decoded GPU pictures the page may queue ahead of the clock. The VA-API
/// surface pool is grown by this many (plus the shown picture and one in
/// flight) so a full queue never starves the decoder.
pub const GPU_QUEUE_FRAMES: usize = 8;
/// Largest RGBA picture converted for the CPU path. Bigger streams are
/// scaled down in the same swscale pass (a 33 MP RGBA picture is 132 MB).
const MAX_OUTPUT_PIXELS: i64 = 4096 * 2304;

/// The size an oversized `source` picture is converted to, or `None` when it
/// already fits `MAX_OUTPUT_PIXELS`.
fn fit_output(source: (u32, u32)) -> Option<(u32, u32)> {
    let pixels = i64::from(source.0) * i64::from(source.1);
    if pixels <= MAX_OUTPUT_PIXELS || source.0 == 0 || source.1 == 0 {
        return None;
    }
    let scale = (MAX_OUTPUT_PIXELS as f64 / pixels as f64).sqrt();
    let even = |value: f64| ((value.floor() as u32).max(2)) & !1;
    Some((even(f64::from(source.0) * scale), even(f64::from(source.1) * scale)))
}

/// Software decoder threads for a stream: big pictures get more threads.
fn decoder_threads(width: i32, height: i32) -> i32 {
    let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
    let pixels = i64::from(width.max(0)) * i64::from(height.max(0));
    let wanted = if pixels > 3840 * 2160 / 2 {
        cores
    } else if pixels > 1920 * 1080 / 2 {
        cores.min(8)
    } else {
        cores.min(4)
    };
    // Frame threads add one picture of delay each, so stop at 8.
    wanted.clamp(1, 8) as i32
}

pub struct VideoFrame {
    pub timestamp: f64,
    pub duration: f64,
    /// The picture as RGBA, at the displayed size when the decoder was given
    /// an `OutputLimit`. For a picture that stays on the GPU
    /// (`surface.is_some()`) this is a 1x1 transparent stand-in; use
    /// `width`/`height` for the size and `cpu_image()` for the pixels.
    pub image: Arc<RgbaImage>,
    /// Picture size in pixels.
    pub width: u32,
    pub height: u32,
    /// The decoded picture as dmabuf planes, when it was exported (VA-API,
    /// zero-copy). The window draws it without any CPU copy.
    pub surface: Option<Arc<aries_gpu_layer::VideoSurface>>,
    /// Source for a late read-back (`cpu_image`) of an exported picture.
    readback: Option<Readback>,
    cpu: std::sync::OnceLock<Arc<RgbaImage>>,
    /// CSS `dynamic-range-limit` of the element when the picture was decoded;
    /// HDR pictures are tone-mapped to SDR sRGB for it (`aries_gpu_layer::hdr`).
    range_limit: DynamicRangeLimit,
}

/// The decoder's VA-API frame, kept so pixels can still be read on demand
/// (drawImage(video), screenshots, capture).
struct Readback(AVFrame);

// SAFETY: the frame is only read, and FFmpeg frames are reference counted.
unsafe impl Send for Readback {}
unsafe impl Sync for Readback {}

impl VideoFrame {
    /// A picture in system memory.
    pub fn software(timestamp: f64, duration: f64, image: Arc<RgbaImage>) -> Self {
        let (width, height) = (image.width, image.height);
        Self::software_scaled(timestamp, duration, image, width, height)
    }

    /// A picture in system memory that was converted smaller than the
    /// stream. `width` and `height` stay the stream's own size.
    pub fn software_scaled(
        timestamp: f64,
        duration: f64,
        image: Arc<RgbaImage>,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            timestamp,
            duration,
            width,
            height,
            image,
            surface: None,
            readback: None,
            cpu: std::sync::OnceLock::new(),
            range_limit: DynamicRangeLimit::default(),
        }
    }

    /// The pixels as RGBA at the stream's own size. Free for software
    /// pictures that were converted whole; an exported GPU picture, or a
    /// picture converted to the displayed size, is converted once on first
    /// use (drawImage(video), screenshots, capture).
    pub fn cpu_image(&self) -> Arc<RgbaImage> {
        let Some(readback) = &self.readback else {
            return self.image.clone();
        };
        self.cpu
            .get_or_init(|| {
                let transferred = (|| -> Result<Arc<RgbaImage>> {
                    let mut scaler = SwsContext::for_frames()
                        .ok_or_else(|| anyhow!("allocate video scaler"))?;
                    if readback.0.format == ffi::AV_PIX_FMT_VAAPI {
                        let mut software = AVFrame::new();
                        software.hwframe_transfer_data(&readback.0)?;
                        convert_pixels(&mut scaler, &software, self.range_limit)
                    } else {
                        // A software picture that was converted smaller
                        // than the stream: convert the kept frame whole.
                        convert_pixels(&mut scaler, &readback.0, self.range_limit)
                    }
                })();
                transferred.unwrap_or_else(|_| self.image.clone())
            })
            .clone()
    }
}

pub(super) struct VideoDecoder {
    codec: AVCodecContext,
    scaler: SwsContext,
    /// Export VA-API pictures as GPU surfaces instead of reading them back.
    export_surfaces: bool,
    limit: OutputLimit,
    range_limit: RangeLimitHandle,
    /// Decodes on the GPU (VA-API).
    hardware: bool,
    /// A hardware AV1 decoder: `Some(low_latency)` until its first picture,
    /// so a failure can switch to dav1d.
    software_fallback: Option<bool>,
    /// A picture came out.
    produced: bool,
    /// Packets sent to a hardware AV1 decoder before its first picture,
    /// replayed to dav1d if the GPU refuses the stream.
    replay: Vec<AVPacket>,
}

/// Bits of `demux::hardware_video_codecs()`.
pub const HW_H264: u8 = 1;
pub const HW_HEVC: u8 = 2;
pub const HW_VP8: u8 = 4;
pub const HW_VP9: u8 = 8;
pub const HW_AV1: u8 = 16;

fn tracing_like_note(error: &RsmpegError) {
    if std::env::var_os("ARIES_DEBUG_MEDIA").is_some() {
        eprintln!("[media] hardware decode error: {error}");
    }
}

pub(super) enum Decoded {
    Frame(AVFrame),
    NeedsPacket,
    EndOfStream,
}

/// True for the video codecs this build can decode.
pub(super) fn is_supported_video(id: ffi::AVCodecID) -> bool {
    matches!(
        id,
        ffi::AV_CODEC_ID_H264
            | ffi::AV_CODEC_ID_HEVC
            | ffi::AV_CODEC_ID_VP8
            | ffi::AV_CODEC_ID_VP9
            | ffi::AV_CODEC_ID_AV1
            | ffi::AV_CODEC_ID_THEORA
    )
}

fn software_decoder(id: ffi::AVCodecID) -> Option<AVCodecRef<'static>> {
    if id == ffi::AV_CODEC_ID_AV1 {
        // dav1d is the fast AV1 software decoder; FFmpeg's own AV1 decoder
        // only works with a hardware accelerator.
        return AVCodec::find_decoder_by_name(c"libdav1d");
    }
    AVCodec::find_decoder(id)
}

fn hardware_decoding_enabled() -> bool {
    std::env::var("ARIES_HW_DECODE").map_or(true, |value| value != "0")
}

/// Opens the first VA-API render node that has a working driver.
fn vaapi_device() -> Option<AVHWDeviceContext> {
    (128..132).find_map(|node| {
        let path = std::ffi::CString::new(format!("/dev/dri/renderD{node}")).ok()?;
        AVHWDeviceContext::create(ffi::AV_HWDEVICE_TYPE_VAAPI, Some(&path), None, 0).ok()
    })
}

impl VideoDecoder {
    pub(super) fn new(parameters: &AVCodecParameters, low_latency: bool) -> Result<Self> {
        super::demux::quiet_ffmpeg_logs();
        let id = parameters.codec_id;
        ensure!(is_supported_video(id), "unsupported video codec");
        if std::env::var_os("ARIES_DEBUG_MEDIA").is_some() {
            eprintln!(
                "[media] video decoder for codec {id} at {}x{}",
                parameters.width, parameters.height
            );
        }
        // AV1 decodes on the GPU (FFmpeg's native AV1 decoder with the VA-API
        // hwaccel) only when the probe saw this GPU decode AV1; a decode
        // error before the first picture still falls back to dav1d (`send`).
        let av1_hardware =
            id != ffi::AV_CODEC_ID_AV1 || super::demux::hardware_video_codecs() & HW_AV1 != 0;
        if hardware_decoding_enabled()
            && id != ffi::AV_CODEC_ID_THEORA
            && av1_hardware
            && let Some(mut decoder) = Self::new_hardware(parameters, low_latency)
        {
            if id == ffi::AV_CODEC_ID_AV1 {
                decoder.software_fallback = Some(low_latency);
            }
            return Ok(decoder);
        }
        Self::new_software(parameters, low_latency)
    }

    fn new_software(parameters: &AVCodecParameters, low_latency: bool) -> Result<Self> {
        let decoder = software_decoder(parameters.codec_id)
            .ok_or_else(|| anyhow!("FFmpeg video decoder is unavailable"))?;
        Self::with_codec(open_codec(&decoder, parameters, low_latency, None)?)
    }

    /// A VA-API decoder, or `None` when there is no device or the codec does
    /// not open on it. AV1 uses FFmpeg's native decoder (dav1d has no hwaccel).
    pub(super) fn new_hardware(parameters: &AVCodecParameters, low_latency: bool) -> Option<Self> {
        let id = parameters.codec_id;
        let device = vaapi_device()?;
        let decoder = if id == ffi::AV_CODEC_ID_AV1 {
            AVCodec::find_decoder_by_name(c"av1")?
        } else {
            AVCodec::find_decoder(id)?
        };
        let codec = open_codec(&decoder, parameters, low_latency, Some(device)).ok()?;
        let mut decoder = Self::with_codec(codec).ok()?;
        decoder.hardware = true;
        Some(decoder)
    }

    /// Replaces a hardware AV1 decoder that failed before its first picture
    /// with dav1d, keeping the output settings.
    fn fall_back_to_software(&mut self) -> Result<()> {
        let low_latency = self.software_fallback.take().unwrap_or(false);
        let parameters = self.codec.extract_codecpar();
        let mut software = Self::new_software(&parameters, low_latency)?;
        software.produced = false;
        software.export_surfaces = self.export_surfaces;
        software.limit = self.limit.clone();
        software.range_limit = self.range_limit.clone();
        *self = software;
        if std::env::var_os("ARIES_DEBUG_MEDIA").is_some() {
            eprintln!("[media] VA-API AV1 failed; decoding with dav1d");
        }
        Ok(())
    }

    fn with_codec(codec: AVCodecContext) -> Result<Self> {
        let scaler = SwsContext::for_frames().ok_or_else(|| anyhow!("allocate video scaler"))?;
        Ok(Self {
            codec,
            scaler,
            export_surfaces: false,
            limit: OutputLimit::default(),
            range_limit: RangeLimitHandle::default(),
            hardware: false,
            software_fallback: None,
            produced: false,
            replay: Vec::new(),
        })
    }

    /// Whether this decoder runs on the GPU (VA-API).
    pub(super) fn is_hardware(&self) -> bool {
        self.hardware
    }

    /// Playback decoders hand VA-API pictures to the window as dmabuf planes
    /// (`ARIES_GPU_VIDEO=0` or `ARIES_GPU_LAYERS=0` turn that off). WebCodecs
    /// decoders keep reading pixels back because script needs them.
    pub(super) fn enable_surface_export(&mut self) {
        self.export_surfaces = super::gpu_surface::enabled();
    }

    /// Playback decoders convert to the displayed size when it is much
    /// smaller than the stream. WebCodecs decoders never call this.
    pub(super) fn set_output_limit(&mut self, limit: OutputLimit) {
        // The same handle carries the element's `dynamic-range-limit`.
        self.range_limit = limit.1.clone();
        self.limit = limit;
    }

    /// Playback decoders follow the element's CSS `dynamic-range-limit`
    /// through this handle. Without it the initial value (`no-limit`) is used.
    pub(super) fn set_range_limit(&mut self, limit: RangeLimitHandle) {
        self.range_limit = limit;
    }

    pub(super) fn receive(&mut self) -> Result<Decoded> {
        match self.codec.receive_frame() {
            Ok(frame) => {
                self.produced = true;
                self.software_fallback = None;
                self.replay.clear();
                Ok(Decoded::Frame(frame))
            }
            Err(RsmpegError::DecoderDrainError) => Ok(Decoded::NeedsPacket),
            Err(RsmpegError::DecoderFlushedError) => Ok(Decoded::EndOfStream),
            Err(error) if self.software_fallback.is_some() && !self.produced => {
                // The GPU refused this AV1 stream: the caller sends the
                // keyframe again to dav1d.
                tracing_like_note(&error);
                let replay = std::mem::take(&mut self.replay);
                self.fall_back_to_software()?;
                // The packets the GPU took (from the keyframe on) go to dav1d.
                for packet in &replay {
                    if self.codec.send_packet(Some(packet)).is_err() {
                        break;
                    }
                }
                self.receive()
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn send(&mut self, packet: Option<&AVPacket>) -> Result<()> {
        // The caller sends only after receive reports EAGAIN. FFmpeg guarantees
        // that both ends cannot return EAGAIN at the same time.
        if self.software_fallback.is_some()
            && !self.produced
            && let Some(packet) = packet
            && self.replay.len() < 64
        {
            self.replay.push(packet.clone());
        }
        match self.codec.send_packet(packet) {
            Ok(()) => Ok(()),
            Err(error) if self.software_fallback.is_some() && !self.produced => {
                tracing_like_note(&error);
                self.fall_back_to_software()?;
                self.codec.send_packet(packet)?;
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn reset(&mut self) {
        self.codec.flush_buffers();
        self.replay.clear();
    }

    pub(super) fn frame(
        &mut self,
        frame: AVFrame,
        origin: i64,
        next_timestamp: &mut f64,
    ) -> Result<VideoFrame> {
        let timestamp = if frame.best_effort_timestamp == ffi::AV_NOPTS_VALUE {
            *next_timestamp
        } else {
            super::demux::as_seconds(frame.best_effort_timestamp.saturating_sub(origin))
        };
        let duration = super::demux::as_seconds(frame.duration.max(0));
        *next_timestamp = timestamp + duration;
        let range_limit = self.range_limit.get();
        if frame.format == ffi::AV_PIX_FMT_VAAPI && self.export_surfaces {
            // Zero-copy: hand the decoder's own GPU surface to the window.
            if let Some(surface) = super::gpu_surface::export(&frame) {
                let (width, height) = (surface.width, surface.height);
                return Ok(VideoFrame {
                    timestamp,
                    duration,
                    image: Arc::new(RgbaImage::try_new(1, 1, vec![0; 4])?),
                    width,
                    height,
                    surface: Some(Arc::new(surface)),
                    readback: Some(Readback(frame)),
                    cpu: std::sync::OnceLock::new(),
                    range_limit,
                });
            }
        }
        let source = (frame.width.max(0) as u32, frame.height.max(0) as u32);
        let target = self.limit.target(source);
        let image = if frame.format == ffi::AV_PIX_FMT_VAAPI {
            // Copy the GPU surface to system memory (NV12) for conversion.
            let mut software = AVFrame::new();
            software.hwframe_transfer_data(&frame)?;
            convert_pixels_to(&mut self.scaler, &software, target, range_limit)?
        } else {
            convert_pixels_to(&mut self.scaler, &frame, target, range_limit)?
        };
        let mut picture = VideoFrame::software_scaled(timestamp, duration, image, source.0, source.1);
        picture.range_limit = range_limit;
        if target.is_some() {
            // Keep the decoded frame (reference counted) so `cpu_image` can
            // still produce the full-size picture on demand.
            picture.readback = Some(Readback(frame));
        }
        Ok(picture)
    }
}

fn open_codec(
    decoder: &AVCodec,
    parameters: &AVCodecParameters,
    low_latency: bool,
    device: Option<AVHWDeviceContext>,
) -> Result<AVCodecContext> {
    let mut codec = AVCodecContext::new(decoder);
    codec.apply_codecpar(parameters)?;
    codec.set_pkt_timebase(MICROSECONDS);
    codec.set_max_pixels(MAX_FRAME_PIXELS);
    let hardware = device.is_some();
    if let Some(device) = device {
        // FFmpeg's default format choice picks the VA-API surface when the
        // driver supports this profile, and software frames otherwise.
        codec.set_hw_device_ctx(device);
        // The decoder's surface pool only covers its own reference frames.
        // Pictures held by the page's frame queue (up to `GPU_QUEUE_FRAMES`)
        // and the one on screen need surfaces of their own, or decoding
        // stalls until the window releases one.
        // SAFETY: a plain integer field of the context, set before `open`.
        unsafe { (*codec.as_mut_ptr()).extra_hw_frames = GPU_QUEUE_FRAMES as i32 + 2 };
    } else {
        codec.set_thread_count(decoder_threads(parameters.width, parameters.height));
        // Frame threads decode several pictures at once. Only an interactive
        // (WebCodecs) decoder needs the one-in-one-out latency of slice threads.
        let mut thread_type = ffi::FF_THREAD_SLICE;
        if !low_latency {
            thread_type |= ffi::FF_THREAD_FRAME;
        }
        codec.set_thread_type(thread_type as i32);
    }
    codec.open(None)?;
    if hardware && std::env::var_os("ARIES_DEBUG_MEDIA").is_some() {
        eprintln!("[media] VA-API hardware decoder opened");
    }
    Ok(codec)
}

fn convert_pixels(
    scaler: &mut SwsContext,
    frame: &AVFrame,
    range_limit: DynamicRangeLimit,
) -> Result<Arc<RgbaImage>> {
    convert_pixels_to(scaler, frame, None, range_limit)
}

/// Converts to packed RGBA, at `target` size when given (swscale scales in
/// the same pass), otherwise at the frame's own size.
fn convert_pixels_to(
    scaler: &mut SwsContext,
    frame: &AVFrame,
    target: Option<(u32, u32)>,
    range_limit: DynamicRangeLimit,
) -> Result<Arc<RgbaImage>> {
    ensure!(
        frame.width > 0 && frame.height > 0 && i64::from(frame.width) * i64::from(frame.height) <= MAX_FRAME_PIXELS,
        "unsupported video dimensions {}x{}",
        frame.width,
        frame.height
    );
    let target = target.or_else(|| fit_output((frame.width as u32, frame.height as u32)));
    let (width, height) = match target {
        Some((width, height)) => (i32::try_from(width)?, i32::try_from(height)?),
        None => (frame.width, frame.height),
    };
    ensure!(
        width > 0 && height > 0 && i64::from(width) * i64::from(height) <= MAX_OUTPUT_PIXELS,
        "unsupported video dimensions {width}x{height}"
    );
    ensure!(!frame.data[0].is_null(), "missing decoded video pixels");
    let hdr = super::gpu_surface::hdr_of(frame);
    if hdr.needs_conversion() {
        return convert_hdr_pixels_to(scaler, frame, (width, height), &hdr, range_limit);
    }

    // Let swscale write into the allocation that will back the published frame.
    // Match FFmpeg's largest SIMD alignment and leave padding past the plane.
    const ALIGNMENT: usize = 64;
    let row_bytes = width as usize * 4;
    let rows = height as usize;
    let stride = row_bytes.next_multiple_of(ALIGNMENT);
    let mut pixels =
        vec![0; stride * rows + ALIGNMENT - 1 + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize];
    let offset = pixels.as_ptr().align_offset(ALIGNMENT);

    let mut rgba = AVFrame::new();
    rgba.set_width(width);
    rgba.set_height(height);
    rgba.set_format(ffi::AV_PIX_FMT_RGBA);
    rgba.set_colorspace(ffi::AVCOL_SPC_RGB);
    rgba.set_color_range(ffi::AVCOL_RANGE_JPEG);
    rgba.set_color_primaries(frame.color_primaries);
    rgba.set_color_trc(frame.color_trc);
    // The destination frame borrows initialized storage for this synchronous
    // conversion. With no AVBufferRef attached, dropping it leaves pixels owned by Rust.
    rgba.data_mut()[0] = pixels[offset..].as_mut_ptr();
    rgba.linesize_mut()[0] = i32::try_from(stride)?;
    scaler.convert_frame(frame, &mut rgba)?;
    drop(rgba);

    let packed_len = row_bytes * rows;
    if stride != row_bytes {
        for row in 0..rows {
            let start = offset + row * stride;
            pixels.copy_within(start..start + row_bytes, row * row_bytes);
        }
    } else if offset != 0 {
        pixels.copy_within(offset..offset + packed_len, 0);
    }
    pixels.truncate(packed_len);
    Ok(Arc::new(RgbaImage::try_new(
        width as u32,
        height as u32,
        pixels,
    )?))
}

/// PQ, HLG and BT.2020 pictures: swscale makes 16-bit R'G'B' (no transfer
/// change, the destination carries the source's tags), then the tone map of
/// `aries_gpu_layer::hdr` writes SDR sRGB RGBA8. 16 bits keep PQ's dark
/// range free of banding.
fn convert_hdr_pixels_to(
    scaler: &mut SwsContext,
    frame: &AVFrame,
    (width, height): (i32, i32),
    hdr: &HdrInfo,
    range_limit: DynamicRangeLimit,
) -> Result<Arc<RgbaImage>> {
    const ALIGNMENT: usize = 64;
    let rows = height as usize;
    let stride = (width as usize * 8).next_multiple_of(ALIGNMENT);
    let mut pixels =
        vec![0u8; stride * rows + ALIGNMENT - 1 + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize];
    let offset = pixels.as_ptr().align_offset(ALIGNMENT);

    let mut wide = AVFrame::new();
    wide.set_width(width);
    wide.set_height(height);
    wide.set_format(ffi::AV_PIX_FMT_RGBA64LE);
    wide.set_colorspace(ffi::AVCOL_SPC_RGB);
    wide.set_color_range(ffi::AVCOL_RANGE_JPEG);
    wide.set_color_primaries(frame.color_primaries);
    wide.set_color_trc(frame.color_trc);
    // Same borrowing scheme as `convert_pixels_to`: Rust owns the storage.
    wide.data_mut()[0] = pixels[offset..].as_mut_ptr();
    wide.linesize_mut()[0] = i32::try_from(stride)?;
    scaler.convert_frame(frame, &mut wide)?;
    drop(wide);

    let map = ToneMap::new(hdr, aries_gpu_layer::hdr::effective_headroom(range_limit));
    let mapped = with_tone_mapper(map, |mapper| {
        mapper.convert_rgba64le(&pixels[offset..], stride, width as usize, rows)
    })
    .ok_or_else(|| anyhow!("HDR picture buffer is too small"))?;
    Ok(Arc::new(RgbaImage::try_new(width as u32, height as u32, mapped)?))
}

thread_local! {
    /// The lookup tables of the last tone map, rebuilt only when the stream or
    /// the headroom changes.
    static TONE_MAPPER: std::cell::RefCell<Option<ToneMapper>> = const { std::cell::RefCell::new(None) };
}

fn with_tone_mapper<T>(map: ToneMap, use_mapper: impl FnOnce(&ToneMapper) -> T) -> T {
    TONE_MAPPER.with(|cached| {
        let mut cached = cached.borrow_mut();
        if cached.as_ref().is_none_or(|mapper| *mapper.tone_map() != map) {
            *cached = Some(ToneMapper::new(map));
        }
        use_mapper(cached.as_ref().expect("tone mapper was just built"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_aligned_and_padded_rows_to_packed_rgba() -> Result<()> {
        let mut scaler = SwsContext::for_frames().expect("video scaler");
        for width in [16, 17] {
            let mut source = AVFrame::new();
            source.set_width(width);
            source.set_height(3);
            source.set_format(ffi::AV_PIX_FMT_RGB24);
            source.set_colorspace(ffi::AVCOL_SPC_RGB);
            source.set_color_range(ffi::AVCOL_RANGE_JPEG);
            source.alloc_buffer()?;

            let mut expected = Vec::new();
            for y in 0..3_usize {
                for x in 0..width as usize {
                    let [r, g, b] = [x as u8 * 4, y as u8 * 60, 170];
                    let offset = y * source.linesize[0] as usize + x * 3;
                    // The RGB24 plane has writable storage for all three channels.
                    unsafe {
                        source.data[0]
                            .add(offset)
                            .cast::<[u8; 3]>()
                            .write([r, g, b]);
                    }
                    expected.extend_from_slice(&[r, g, b, 255]);
                }
            }

            let image = convert_pixels(&mut scaler, &source, DynamicRangeLimit::default())?;
            assert_eq!((image.width, image.height), (width as u32, 3));
            assert_eq!(image.rgba, expected);
        }
        Ok(())
    }

    #[test]
    fn pq_picture_is_tone_mapped_to_sdr() -> Result<()> {
        let mut scaler = SwsContext::for_frames().expect("video scaler");
        let mut source = AVFrame::new();
        source.set_width(16);
        source.set_height(2);
        source.set_format(ffi::AV_PIX_FMT_RGB24);
        source.set_colorspace(ffi::AVCOL_SPC_RGB);
        source.set_color_range(ffi::AVCOL_RANGE_JPEG);
        source.set_color_primaries(ffi::AVCOL_PRI_BT2020);
        source.set_color_trc(ffi::AVCOL_TRC_SMPTE2084);
        source.alloc_buffer()?;
        for y in 0..2_usize {
            for x in 0..16_usize {
                let offset = y * source.linesize[0] as usize + x * 3;
                // A PQ code of 255 is 10000 nits, far above the stream's peak.
                // SAFETY: the RGB24 plane has room for three bytes per pixel.
                unsafe { source.data[0].add(offset).cast::<[u8; 3]>().write([255, 255, 255]) };
            }
        }
        let image = convert_pixels(&mut scaler, &source, DynamicRangeLimit::default())?;
        assert_eq!((image.width, image.height), (16, 2));
        assert_eq!(&image.rgba[..4], &[255, 255, 255, 255]);
        Ok(())
    }
}
