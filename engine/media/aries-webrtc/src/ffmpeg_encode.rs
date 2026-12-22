//! VP8, VP9 and AV1 encoding through the FFmpeg build Aries links, with the
//! libvpx and libaom encoders that `scripts/build_ffmpeg.sh` turns on.
//! When the build lacks an encoder, [`is_available`] says so and the codec is
//! not offered for sending (receiving needs only decoders).

use crate::ffmpeg_decode::VideoFormat;
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVPacket};
use rsmpeg::avutil::{AVDictionary, AVFrame, ra};
use rsmpeg::error::RsmpegError;
use rsmpeg::ffi;
use rsmpeg::swscale::SwsContext;
use std::ffi::CStr;

/// Encoder names to try for each codec, best first.
fn encoder_names(format: VideoFormat) -> &'static [&'static CStr] {
    match format {
        VideoFormat::Vp8 => &[c"libvpx"],
        VideoFormat::Vp9 => &[c"libvpx-vp9"],
        VideoFormat::Av1 => &[c"libaom-av1", c"libsvtav1", c"librav1e"],
    }
}

fn find_encoder(format: VideoFormat) -> Option<rsmpeg::avcodec::AVCodecRef<'static>> {
    encoder_names(format)
        .iter()
        .find_map(|name| AVCodec::find_encoder_by_name(name))
}

/// True when this FFmpeg build can encode `format`.
pub fn is_available(format: VideoFormat) -> bool {
    find_encoder(format).is_some()
}

pub struct FfmpegEncoder {
    codec: AVCodecContext,
    scaler: SwsContext,
    width: u32,
    height: u32,
    frames: i64,
}

/// Speed-over-size settings for live video.
fn options_for(name: &[u8]) -> Option<AVDictionary> {
    let mut options = None::<AVDictionary>;
    let mut set = |key: &CStr, value: &CStr| {
        options = Some(match options.take() {
            Some(current) => current.set(key, value, 0),
            None => AVDictionary::new(key, value, 0),
        });
    };
    match name {
        b"libvpx" | b"libvpx-vp9" => {
            set(c"deadline", c"realtime");
            set(c"cpu-used", c"8");
            set(c"lag-in-frames", c"0");
            set(c"error-resilient", c"1");
            if name == b"libvpx-vp9" {
                set(c"row-mt", c"1");
            }
        }
        b"libaom-av1" => {
            set(c"cpu-used", c"8");
            set(c"usage", c"realtime");
            set(c"lag-in-frames", c"0");
            set(c"error-resilient", c"1");
        }
        b"libsvtav1" => set(c"preset", c"10"),
        _ => {}
    }
    options
}

impl FfmpegEncoder {
    pub fn new(format: VideoFormat, width: u32, height: u32, bitrate_bps: u32, fps: f32) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("video size must not be zero".into());
        }
        // SAFETY: setting FFmpeg's global log level has no preconditions.
        unsafe { ffi::av_log_set_level(ffi::AV_LOG_ERROR as i32) };
        let encoder = find_encoder(format).ok_or_else(|| format!("this FFmpeg build has no {format:?} encoder"))?;
        let fps = if fps.is_finite() && fps >= 1.0 { fps } else { 30.0 };
        let fps_int = fps.round() as i32;
        let mut codec = AVCodecContext::new(&encoder);
        codec.set_width(i32::try_from(width).map_err(|e| e.to_string())?);
        codec.set_height(i32::try_from(height).map_err(|e| e.to_string())?);
        codec.set_pix_fmt(ffi::AV_PIX_FMT_YUV420P);
        codec.set_time_base(ra(1, fps_int));
        codec.set_framerate(ra(fps_int, 1));
        codec.set_gop_size(fps_int * 2);
        codec.set_max_b_frames(0);
        codec.set_thread_count(4);
        codec.set_bit_rate(i64::from(bitrate_bps));
        let mut options = options_for(encoder.name().to_bytes());
        codec.open(options.take()).map_err(|e| e.to_string())?;
        let scaler = SwsContext::for_frames().ok_or("allocate video scaler")?;
        Ok(Self { codec, scaler, width, height, frames: 0 })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Encodes one RGBA picture (scaled to the encoder size when it differs).
    /// Returns the encoded frame, or None while the encoder buffers.
    pub fn encode(&mut self, rgba: &[u8], source_width: u32, source_height: u32, force_key: bool) -> Option<Vec<u8>> {
        let mut frame = self.convert(rgba, source_width, source_height)?;
        frame.set_pts(self.frames);
        self.frames += 1;
        if force_key {
            frame.set_pict_type(ffi::AV_PICTURE_TYPE_I);
        }
        self.codec.send_frame(Some(&frame)).ok()?;
        let mut out = Vec::new();
        loop {
            match self.codec.receive_packet() {
                Ok(packet) => out.extend_from_slice(&packet_bytes(&packet)),
                Err(RsmpegError::EncoderDrainError | RsmpegError::EncoderFlushedError) => break,
                Err(_) => return None,
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn convert(&mut self, rgba: &[u8], width: u32, height: u32) -> Option<AVFrame> {
        let row_bytes = width as usize * 4;
        if width == 0 || height == 0 || rgba.len() < row_bytes * height as usize {
            return None;
        }
        let mut source = AVFrame::new();
        source.set_width(i32::try_from(width).ok()?);
        source.set_height(i32::try_from(height).ok()?);
        source.set_format(ffi::AV_PIX_FMT_RGBA);
        source.set_colorspace(ffi::AVCOL_SPC_RGB);
        source.set_color_range(ffi::AVCOL_RANGE_JPEG);
        source.alloc_buffer().ok()?;
        let stride = source.linesize[0] as usize;
        for row in 0..height as usize {
            // SAFETY: the plane holds `height` rows of `stride >= row_bytes` bytes and
            // `rgba` was checked to hold `height` packed rows.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    rgba.as_ptr().add(row * row_bytes),
                    source.data[0].add(row * stride),
                    row_bytes,
                );
            }
        }
        let mut target = AVFrame::new();
        target.set_width(i32::try_from(self.width).ok()?);
        target.set_height(i32::try_from(self.height).ok()?);
        target.set_format(ffi::AV_PIX_FMT_YUV420P);
        target.set_colorspace(ffi::AVCOL_SPC_BT709);
        target.set_color_range(ffi::AVCOL_RANGE_MPEG);
        self.scaler.convert_frame(&source, &mut target).ok()?;
        Some(target)
    }
}

fn packet_bytes(packet: &AVPacket) -> Vec<u8> {
    if packet.data.is_null() || packet.size <= 0 {
        return Vec::new();
    }
    // SAFETY: FFmpeg guarantees `data` points at `size` readable bytes.
    unsafe { std::slice::from_raw_parts(packet.data, packet.size as usize) }.to_vec()
}
