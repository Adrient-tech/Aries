//! VP8, VP9 and AV1 decoding through the FFmpeg build Aries already links
//! (decoders only; there is no VP8/VP9/AV1 encoder in that build, so Aries can
//! receive these codecs but sends H.264).

use aries_image::RgbaImage;
use rsmpeg::avcodec::{AVCodec, AVCodecContext, AVPacket};
use rsmpeg::avutil::AVFrame;
use rsmpeg::ffi;
use rsmpeg::swscale::SwsContext;

const MAX_PIXELS: i64 = 4096 * 2304;
const ALIGNMENT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoFormat {
    Vp8,
    Vp9,
    Av1,
}

pub struct FfmpegDecoder {
    codec: AVCodecContext,
    scaler: SwsContext,
}

impl FfmpegDecoder {
    pub fn new(format: VideoFormat) -> Result<Self, String> {
        let decoder = match format {
            VideoFormat::Vp8 => AVCodec::find_decoder(ffi::AV_CODEC_ID_VP8),
            VideoFormat::Vp9 => AVCodec::find_decoder(ffi::AV_CODEC_ID_VP9),
            // FFmpeg's own AV1 decoder needs a hardware accelerator; dav1d is the software one.
            VideoFormat::Av1 => AVCodec::find_decoder_by_name(c"libdav1d"),
        }
        .ok_or_else(|| format!("no FFmpeg decoder for {format:?}"))?;
        let mut codec = AVCodecContext::new(&decoder);
        codec.set_max_pixels(MAX_PIXELS);
        codec.set_thread_count(2);
        codec.set_thread_type(ffi::FF_THREAD_SLICE as i32);
        codec.open(None).map_err(|e| e.to_string())?;
        let scaler = SwsContext::for_frames().ok_or("allocate video scaler")?;
        Ok(Self { codec, scaler })
    }

    /// Decodes one frame (VP8/VP9) or temporal unit (AV1). None while the decoder needs more data.
    pub fn decode(&mut self, data: &[u8]) -> Option<RgbaImage> {
        if data.is_empty() {
            return None;
        }
        let mut packet = AVPacket::new();
        // SAFETY: av_new_packet allocates `len` writable bytes (plus padding) into
        // `packet.data`, which is filled completely before use.
        unsafe {
            let status = ffi::av_new_packet(packet.as_mut_ptr(), i32::try_from(data.len()).ok()?);
            if status < 0 {
                return None;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), packet.data, data.len());
        }
        self.codec.send_packet(Some(&packet)).ok()?;
        let frame = self.codec.receive_frame().ok()?;
        self.convert(&frame)
    }

    fn convert(&mut self, frame: &AVFrame) -> Option<RgbaImage> {
        let (width, height) = (frame.width, frame.height);
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > MAX_PIXELS || frame.data[0].is_null() {
            return None;
        }
        let row_bytes = width as usize * 4;
        let rows = height as usize;
        let stride = row_bytes.next_multiple_of(ALIGNMENT);
        let mut pixels = vec![0u8; stride * rows + ALIGNMENT - 1 + ffi::AV_INPUT_BUFFER_PADDING_SIZE as usize];
        let offset = pixels.as_ptr().align_offset(ALIGNMENT);

        let mut rgba = AVFrame::new();
        rgba.set_width(width);
        rgba.set_height(height);
        rgba.set_format(ffi::AV_PIX_FMT_RGBA);
        rgba.set_colorspace(ffi::AVCOL_SPC_RGB);
        rgba.set_color_range(ffi::AVCOL_RANGE_JPEG);
        rgba.set_color_primaries(frame.color_primaries);
        rgba.set_color_trc(frame.color_trc);
        // The destination frame borrows `pixels` for this synchronous conversion only.
        rgba.data_mut()[0] = pixels[offset..].as_mut_ptr();
        rgba.linesize_mut()[0] = i32::try_from(stride).ok()?;
        self.scaler.convert_frame(frame, &mut rgba).ok()?;
        drop(rgba);

        let mut packed = Vec::with_capacity(row_bytes * rows);
        for row in 0..rows {
            let start = offset + row * stride;
            packed.extend_from_slice(&pixels[start..start + row_bytes]);
        }
        Some(RgbaImage { width: width as u32, height: height as u32, rgba: packed })
    }
}
