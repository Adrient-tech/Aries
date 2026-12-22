//! H.264 through Cisco OpenH264 (built from source by the `openh264` crate).
//! Compiled only with the `h264` feature; see Cargo.toml for the patent note.

use crate::codec::VideoSendParameters;
use aries_image::RgbaImage;
use openh264::OpenH264API;
use openh264::decoder::Decoder;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, UsageType};
use openh264::formats::{RgbaSliceU8, YUVBuffer, YUVSource};

const MAX_ENCODE_WIDTH: usize = 1280;
/// Force an IDR frame this often so late joiners and lossy links recover.
const KEYFRAME_EVERY: u32 = 60;
const DEFAULT_BITRATE_BPS: u32 = 1_500_000;

pub struct VideoEncoder {
    encoder: Encoder,
    frames: u32,
    parameters: VideoSendParameters,
}

fn build_encoder(parameters: &VideoSendParameters) -> Result<Encoder, String> {
    let mut config = EncoderConfig::new()
        .usage_type(UsageType::CameraVideoRealTime)
        .skip_frames(false)
        .intra_frame_period(IntraFramePeriod::from_num_frames(KEYFRAME_EVERY))
        .bitrate(BitRate::from_bps(parameters.max_bitrate_bps.unwrap_or(DEFAULT_BITRATE_BPS)));
    if let Some(rate) = parameters.max_framerate {
        config = config.max_frame_rate(FrameRate::from_hz(rate.max(1.0)));
    }
    Encoder::with_api_config(OpenH264API::from_source(), config).map_err(|e| e.to_string())
}

impl VideoEncoder {
    pub fn new(parameters: VideoSendParameters) -> Result<Self, String> {
        Ok(Self { encoder: build_encoder(&parameters)?, frames: 0, parameters })
    }

    pub fn parameters(&self) -> VideoSendParameters {
        self.parameters
    }

    /// Applies new sender parameters; the encoder is rebuilt when bitrate or
    /// frame rate changed (the next frame is then an IDR).
    pub fn set_parameters(&mut self, parameters: VideoSendParameters) {
        let rebuild = parameters.max_bitrate_bps != self.parameters.max_bitrate_bps
            || parameters.max_framerate != self.parameters.max_framerate;
        self.parameters = parameters;
        if rebuild
            && let Ok(encoder) = build_encoder(&parameters)
        {
            self.encoder = encoder;
            self.frames = 0;
        }
    }

    /// Returns an Annex-B access unit, or None when the encoder produced nothing.
    pub fn encode(&mut self, image: &RgbaImage) -> Option<Vec<u8>> {
        let (rgba, width, height) = fit_even(image, self.parameters.scale_down_by);
        if width == 0 || height == 0 {
            return None;
        }
        let yuv = YUVBuffer::from_rgba8_source(RgbaSliceU8::new(&rgba, (width, height)));
        if self.frames % KEYFRAME_EVERY == 0 {
            self.encoder.force_intra_frame();
        }
        self.frames = self.frames.wrapping_add(1);
        let stream = self.encoder.encode(&yuv).ok()?;
        let bytes = stream.to_vec();
        (!bytes.is_empty()).then_some(bytes)
    }

    /// The next frame will be a keyframe (a peer asked for one).
    pub fn request_keyframe(&mut self) {
        self.frames = 0;
    }
}

/// H.264 needs even dimensions; frames are scaled down (nearest neighbour) by
/// `scale_down_by` and so that the width stays within the software-encoding budget.
fn fit_even(image: &RgbaImage, scale_down_by: f32) -> (Vec<u8>, usize, usize) {
    let (sw, sh) = (image.width as usize, image.height as usize);
    let mut scale = scale_down_by.max(1.0);
    if sw as f32 / scale > MAX_ENCODE_WIDTH as f32 {
        scale = sw as f32 / MAX_ENCODE_WIDTH as f32;
    }
    let dw = (((sw as f32 / scale) as usize) & !1).max(2);
    let dh = (((sh as f32 / scale) as usize) & !1).max(2);
    if scale == 1.0 && dw == sw && dh == sh {
        return (image.rgba.clone(), dw, dh);
    }
    let mut out = vec![0u8; dw * dh * 4];
    for y in 0..dh {
        let sy = ((y as f32 * scale) as usize).min(sh - 1);
        for x in 0..dw {
            let sx = ((x as f32 * scale) as usize).min(sw - 1);
            let from = (sy * sw + sx) * 4;
            let to = (y * dw + x) * 4;
            out[to..to + 4].copy_from_slice(&image.rgba[from..from + 4]);
        }
    }
    (out, dw, dh)
}

pub struct VideoDecoder {
    decoder: Decoder,
}

impl VideoDecoder {
    pub fn new() -> Result<Self, String> {
        Ok(Self { decoder: Decoder::new().map_err(|e| e.to_string())? })
    }

    /// Decodes one Annex-B access unit. None until a keyframe has arrived or on a corrupt unit.
    pub fn decode(&mut self, annex_b: &[u8]) -> Option<RgbaImage> {
        let yuv = self.decoder.decode(annex_b).ok()??;
        let (width, height) = yuv.dimensions();
        let mut rgba = vec![0u8; width * height * 4];
        yuv.write_rgba8(&mut rgba);
        Some(RgbaImage { width: width as u32, height: height as u32, rgba })
    }
}

