//! Animated raster images: GIF, animated WebP and APNG.
//!
//! [`decode_animated_image`] returns every frame already composited onto the
//! full canvas (disposal and blend rules applied), together with the frame
//! delays and the loop count. The caller owns the timeline: the `<img>`
//! resource owner picks a frame with [`AnimatedImage::frame_at`] and the
//! `ImageDecoder` script API hands out single frames by index.
//!
//! Limits (all enforced while decoding, so a hostile file cannot allocate more):
//! * at most [`MAX_ANIMATION_FRAMES`] frames,
//! * at most [`MAX_ANIMATION_DECODED_BYTES`] of composited RGBA over all frames.
//!
//! When a file exceeds a limit the frames decoded so far are kept and
//! [`AnimatedImage::truncated`] is set; the animation then loops over the kept
//! frames. A file whose first frame already exceeds the budget is an error.

use std::io::Cursor;

use image::{AnimationDecoder, ImageDecoder, Limits};

use crate::{
    MAX_DECODED_RGBA_BYTES, MAX_ENCODED_IMAGE_BYTES, RasterDecodeError, RasterImageFormat,
    RgbaImage, RgbaImageError, rgba::checked_rgba_len,
};

/// Most frames kept for one animation.
pub const MAX_ANIMATION_FRAMES: usize = 4096;
/// Most composited RGBA bytes kept for one animation (all frames together).
pub const MAX_ANIMATION_DECODED_BYTES: usize = 256 * 1024 * 1024;
/// Delay applied to a frame whose declared delay is 10 ms or shorter. Pages
/// that declare 0 or 10 ms expect the common 100 ms playback rate.
pub const MIN_DISPLAY_DELAY_MS: u32 = 100;
const SHORT_DELAY_THRESHOLD_MS: u32 = 10;

/// How often an animation plays.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnimationLoops {
    Infinite,
    /// Total number of plays (1 means "play once").
    Finite(u32),
}

impl AnimationLoops {
    /// The `ImageTrack.repetitionCount` value: extra plays after the first,
    /// or `None` for infinity (script sees `Infinity`).
    pub fn repetition_count(self) -> Option<u32> {
        match self {
            Self::Infinite => None,
            Self::Finite(plays) => Some(plays.saturating_sub(1)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimationFrame {
    /// Full-canvas composited pixels (straight alpha).
    pub image: RgbaImage,
    /// Delay declared by the file, in milliseconds.
    pub duration_ms: u32,
}

impl AnimationFrame {
    /// Delay used for playback: very short declared delays become 100 ms.
    pub fn display_duration_ms(&self) -> u32 {
        if self.duration_ms <= SHORT_DELAY_THRESHOLD_MS {
            MIN_DISPLAY_DELAY_MS
        } else {
            self.duration_ms
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimatedImage {
    pub format: RasterImageFormat,
    pub width: u32,
    pub height: u32,
    pub loops: AnimationLoops,
    pub frames: Vec<AnimationFrame>,
    /// True when a frame or byte limit cut the animation short.
    pub truncated: bool,
}

/// Where the timeline is at a given elapsed time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FramePosition {
    pub index: usize,
    /// True once a finite animation has played all its loops (the last frame stays).
    pub finished: bool,
    /// Milliseconds until the next frame change, `None` when no change follows.
    pub next_change_ms: Option<u64>,
}

/// Frame delays and loop count without the pixels. Cheap to keep next to
/// frames that live in another container (for example `Arc<RgbaImage>` per frame).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimationTimeline {
    /// Playback delay of each frame in milliseconds (short delays already raised).
    display_ms: Vec<u32>,
    loops: AnimationLoops,
}

impl AnimationTimeline {
    /// Builds a timeline from the delays declared by the file.
    pub fn new(declared_ms: impl IntoIterator<Item = u32>, loops: AnimationLoops) -> Self {
        let display_ms = declared_ms
            .into_iter()
            .map(|declared| {
                if declared <= SHORT_DELAY_THRESHOLD_MS { MIN_DISPLAY_DELAY_MS } else { declared }
            })
            .collect();
        Self { display_ms, loops }
    }

    pub fn frame_count(&self) -> usize {
        self.display_ms.len()
    }

    pub fn loops(&self) -> AnimationLoops {
        self.loops
    }

    /// Playback length of one pass.
    pub fn loop_duration_ms(&self) -> u64 {
        self.display_ms.iter().map(|&ms| u64::from(ms)).sum()
    }

    /// Frame to show `elapsed_ms` after playback started.
    pub fn frame_at(&self, elapsed_ms: u64) -> FramePosition {
        let last = self.display_ms.len().saturating_sub(1);
        let period = self.loop_duration_ms();
        if self.display_ms.len() <= 1 || period == 0 {
            return FramePosition { index: 0, finished: true, next_change_ms: None };
        }
        if let AnimationLoops::Finite(plays) = self.loops {
            let total = period.saturating_mul(u64::from(plays.max(1)));
            if elapsed_ms >= total {
                return FramePosition { index: last, finished: true, next_change_ms: None };
            }
        }
        let position = elapsed_ms % period;
        let mut start = 0_u64;
        for (index, &ms) in self.display_ms.iter().enumerate() {
            let end = start + u64::from(ms);
            if position < end {
                return FramePosition { index, finished: false, next_change_ms: Some(end - position) };
            }
            start = end;
        }
        FramePosition { index: last, finished: false, next_change_ms: Some(1) }
    }
}

impl AnimatedImage {
    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    /// Retained RGBA bytes over all frames.
    pub fn byte_len(&self) -> usize {
        self.frames.iter().map(|frame| frame.image.byte_len()).sum()
    }

    pub fn timeline(&self) -> AnimationTimeline {
        AnimationTimeline::new(self.frames.iter().map(|frame| frame.duration_ms), self.loops)
    }

    /// Playback length of one pass, using display delays.
    pub fn loop_duration_ms(&self) -> u64 {
        self.timeline().loop_duration_ms()
    }

    /// Start of each frame on the declared timeline (not the display timeline), microseconds.
    pub fn declared_timestamps_us(&self) -> Vec<u64> {
        let mut at = 0_u64;
        self.frames
            .iter()
            .map(|frame| {
                let start = at;
                at += u64::from(frame.duration_ms) * 1000;
                start
            })
            .collect()
    }

    /// Frame to show `elapsed_ms` after playback started.
    pub fn frame_at(&self, elapsed_ms: u64) -> FramePosition {
        self.timeline().frame_at(elapsed_ms)
    }
}

/// Cheap check on the container headers: does this file hold more than one frame?
/// Reads only headers/block structure; nothing is decoded.
pub fn is_animated_image(bytes: &[u8]) -> bool {
    match sniff(bytes) {
        Some(RasterImageFormat::Gif) => gif_has_multiple_frames(bytes),
        Some(RasterImageFormat::WebP) => webp_is_animated(bytes),
        Some(RasterImageFormat::Png) => apng_is_animated(bytes),
        Some(RasterImageFormat::Avif) => crate::avif::is_animated(bytes),
        Some(RasterImageFormat::Jxl) => crate::jxl::is_animated(bytes),
        _ => false,
    }
}

fn sniff(bytes: &[u8]) -> Option<RasterImageFormat> {
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(RasterImageFormat::Gif)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(RasterImageFormat::WebP)
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(RasterImageFormat::Png)
    } else if crate::avif::is_avif(bytes) {
        Some(RasterImageFormat::Avif)
    } else if crate::jxl::is_jxl(bytes) {
        Some(RasterImageFormat::Jxl)
    } else {
        None
    }
}

fn gif_has_multiple_frames(bytes: &[u8]) -> bool {
    if bytes.len() < 13 {
        return false;
    }
    let mut at = 13_usize;
    let flags = bytes[10];
    if flags & 0x80 != 0 {
        at += 3 * (1_usize << ((flags & 0x07) + 1));
    }
    let skip_sub_blocks = |mut at: usize| -> Option<usize> {
        loop {
            let size = *bytes.get(at)? as usize;
            at += 1;
            if size == 0 {
                return Some(at);
            }
            at = at.checked_add(size)?;
        }
    };
    let mut images = 0;
    while let Some(&tag) = bytes.get(at) {
        match tag {
            0x21 => {
                let Some(next) = skip_sub_blocks(at + 2) else { return images > 1 };
                at = next;
            }
            0x2c => {
                images += 1;
                if images > 1 {
                    return true;
                }
                let Some(&local) = bytes.get(at + 9) else { return false };
                at += 10;
                if local & 0x80 != 0 {
                    at += 3 * (1_usize << ((local & 0x07) + 1));
                }
                at += 1; // LZW minimum code size
                let Some(next) = skip_sub_blocks(at) else { return false };
                at = next;
            }
            _ => return images > 1,
        }
    }
    images > 1
}

fn webp_is_animated(bytes: &[u8]) -> bool {
    // RIFF header (12) then the first chunk; an animated file starts with VP8X
    // whose flag byte has the animation bit (0x02).
    bytes.len() >= 21 && &bytes[12..16] == b"VP8X" && bytes[20] & 0x02 != 0
}

fn apng_is_animated(bytes: &[u8]) -> bool {
    let mut at = 8_usize;
    while at + 8 <= bytes.len() {
        let length = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        let kind = &bytes[at + 4..at + 8];
        match kind {
            b"acTL" => return true,
            b"IDAT" | b"IEND" => return false,
            _ => {}
        }
        let Some(next) = at.checked_add(12).and_then(|value| value.checked_add(length)) else {
            return false;
        };
        at = next;
    }
    false
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODED_RGBA_BYTES as u64);
    limits
}

struct Collector {
    width: u32,
    height: u32,
    frames: Vec<AnimationFrame>,
    bytes: usize,
    max_bytes: usize,
    truncated: bool,
}

impl Collector {
    fn new(width: u32, height: u32, max_bytes: usize) -> Self {
        Self { width, height, frames: Vec::new(), bytes: 0, max_bytes, truncated: false }
    }

    /// Returns false when the frame was refused (limit) and decoding must stop.
    fn push(&mut self, rgba: Vec<u8>, duration_ms: u32) -> Result<bool, RasterDecodeError> {
        let frame_bytes = rgba.len();
        if self.frames.len() >= MAX_ANIMATION_FRAMES
            || self.bytes.saturating_add(frame_bytes) > self.max_bytes
        {
            if self.frames.is_empty() {
                return Err(RasterDecodeError::InvalidOutput(RgbaImageError::BufferBudgetExceeded {
                    width: self.width,
                    height: self.height,
                    required: frame_bytes,
                    max: self.max_bytes,
                }));
            }
            self.truncated = true;
            return Ok(false);
        }
        let image = RgbaImage::try_new(self.width, self.height, rgba)?;
        self.bytes += frame_bytes;
        self.frames.push(AnimationFrame { image, duration_ms });
        Ok(true)
    }
}

fn delay_ms(delay: image::Delay) -> u32 {
    let (numer, denom) = delay.numer_denom_ms();
    if denom == 0 {
        return 0;
    }
    ((u64::from(numer) + u64::from(denom) / 2) / u64::from(denom)).min(u64::from(u32::MAX)) as u32
}

fn loops_from_image(count: image::metadata::LoopCount) -> AnimationLoops {
    match count {
        image::metadata::LoopCount::Infinite => AnimationLoops::Infinite,
        image::metadata::LoopCount::Finite(times) => AnimationLoops::Finite(times.get()),
    }
}

/// Decodes every frame of a GIF, animated WebP or APNG, and a still image of
/// any admitted format as a one-frame animation.
pub fn decode_animated_image(bytes: &[u8]) -> Result<AnimatedImage, RasterDecodeError> {
    decode_animated_image_with_limit(bytes, MAX_ANIMATION_DECODED_BYTES)
}

/// Like [`decode_animated_image`] with a caller-chosen cap on the composited
/// RGBA kept over all frames (never above [`MAX_ANIMATION_DECODED_BYTES`]).
pub fn decode_animated_image_with_limit(
    bytes: &[u8],
    max_decoded_bytes: usize,
) -> Result<AnimatedImage, RasterDecodeError> {
    let max_decoded_bytes = max_decoded_bytes.min(MAX_ANIMATION_DECODED_BYTES);
    if bytes.len() > MAX_ENCODED_IMAGE_BYTES {
        return Err(RasterDecodeError::EncodedBufferBudgetExceeded {
            actual: bytes.len(),
            max: MAX_ENCODED_IMAGE_BYTES,
        });
    }
    // Out-of-process decoding when the browser installed it. Every frame is
    // checked against the canvas size and the limits before it is accepted.
    if let Some(remote) = crate::remote::remote_animation()
        && let Some(animation) = remote(bytes, max_decoded_bytes)
        && remote_animation_is_valid(&animation, max_decoded_bytes)
    {
        return Ok(animation);
    }
    match sniff(bytes) {
        Some(RasterImageFormat::Gif) => decode_gif(bytes, max_decoded_bytes),
        Some(RasterImageFormat::WebP) if webp_is_animated(bytes) => {
            decode_webp(bytes, max_decoded_bytes)
        }
        Some(RasterImageFormat::Png) if apng_is_animated(bytes) => {
            decode_apng(bytes, max_decoded_bytes)
        }
        Some(RasterImageFormat::Avif) if crate::avif::is_animated(bytes) => {
            decode_avif_sequence(bytes, max_decoded_bytes)
        }
        Some(RasterImageFormat::Jxl) if crate::jxl::is_animated(bytes) => {
            decode_jxl_sequence(bytes, max_decoded_bytes)
        }
        _ => decode_still(bytes),
    }
}

fn remote_animation_is_valid(animation: &AnimatedImage, max_decoded_bytes: usize) -> bool {
    let Some(frame_bytes) = crate::rgba::checked_rgba_len(animation.width, animation.height).ok()
    else {
        return false;
    };
    !animation.frames.is_empty()
        && animation.frames.len() <= MAX_ANIMATION_FRAMES
        && animation
            .frames
            .len()
            .checked_mul(frame_bytes)
            .is_some_and(|total| total <= max_decoded_bytes.max(frame_bytes))
        && animation.frames.iter().all(|frame| {
            frame.image.width == animation.width
                && frame.image.height == animation.height
                && frame.image.rgba.len() == frame_bytes
        })
}

fn decode_still(bytes: &[u8]) -> Result<AnimatedImage, RasterDecodeError> {
    let decoded = crate::decode_raster_image(bytes)?;
    Ok(AnimatedImage {
        format: decoded.metadata.format,
        width: decoded.image.width,
        height: decoded.image.height,
        loops: AnimationLoops::Finite(1),
        frames: vec![AnimationFrame { image: decoded.image, duration_ms: 0 }],
        truncated: false,
    })
}

fn decode_avif_sequence(bytes: &[u8], max_bytes: usize) -> Result<AnimatedImage, RasterDecodeError> {
    let sequence = crate::avif::decode_sequence(bytes, max_bytes, MAX_ANIMATION_FRAMES)
        .map_err(|error| RasterDecodeError::Avif(error.to_string()))?;
    let mut frames = Vec::with_capacity(sequence.frames.len());
    for (rgba, duration_ms) in sequence.frames {
        frames.push(AnimationFrame {
            image: RgbaImage::try_new(sequence.width, sequence.height, rgba)?,
            duration_ms,
        });
    }
    Ok(AnimatedImage {
        format: RasterImageFormat::Avif,
        width: sequence.width,
        height: sequence.height,
        loops: AnimationLoops::Infinite,
        frames,
        truncated: sequence.truncated,
    })
}

fn decode_jxl_sequence(bytes: &[u8], max_bytes: usize) -> Result<AnimatedImage, RasterDecodeError> {
    let sequence = crate::jxl::decode_sequence(bytes, max_bytes, MAX_ANIMATION_FRAMES)
        .map_err(|error| RasterDecodeError::Jxl(error.to_string()))?;
    let mut frames = Vec::with_capacity(sequence.frames.len());
    for (rgba, duration_ms) in sequence.frames {
        frames.push(AnimationFrame {
            image: RgbaImage::try_new(sequence.width, sequence.height, rgba)?,
            duration_ms,
        });
    }
    Ok(AnimatedImage {
        format: RasterImageFormat::Jxl,
        width: sequence.width,
        height: sequence.height,
        loops: match sequence.loops {
            0 => AnimationLoops::Infinite,
            plays => AnimationLoops::Finite(plays),
        },
        frames,
        truncated: sequence.truncated,
    })
}

fn decode_gif(bytes: &[u8], max_bytes: usize) -> Result<AnimatedImage, RasterDecodeError> {
    let format = RasterImageFormat::Gif;
    let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
        .map_err(|source| RasterDecodeError::Image { format, source })?;
    decoder
        .set_limits(decode_limits())
        .map_err(|source| RasterDecodeError::Image { format, source })?;
    let (width, height) = decoder.dimensions();
    checked_rgba_len(width, height)?;
    let loops = loops_from_image(decoder.loop_count());
    collect_frames(format, width, height, loops, max_bytes, decoder.into_frames())
}

fn decode_webp(bytes: &[u8], max_bytes: usize) -> Result<AnimatedImage, RasterDecodeError> {
    let format = RasterImageFormat::WebP;
    let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
        .map_err(|source| RasterDecodeError::Image { format, source })?;
    decoder
        .set_limits(decode_limits())
        .map_err(|source| RasterDecodeError::Image { format, source })?;
    let (width, height) = decoder.dimensions();
    checked_rgba_len(width, height)?;
    let loops = loops_from_image(decoder.loop_count());
    collect_frames(format, width, height, loops, max_bytes, decoder.into_frames())
}

fn collect_frames(
    format: RasterImageFormat,
    width: u32,
    height: u32,
    loops: AnimationLoops,
    max_bytes: usize,
    frames: image::Frames<'_>,
) -> Result<AnimatedImage, RasterDecodeError> {
    let mut collector = Collector::new(width, height, max_bytes);
    for frame in frames {
        let frame = match frame {
            Ok(frame) => frame,
            // A damaged tail keeps the frames that did decode.
            Err(_) if !collector.frames.is_empty() => {
                collector.truncated = true;
                break;
            }
            Err(source) => return Err(RasterDecodeError::Image { format, source }),
        };
        let duration = delay_ms(frame.delay());
        let buffer = frame.into_buffer();
        if buffer.dimensions() != (width, height) {
            return Err(RasterDecodeError::MetadataMismatch {
                expected_width: width,
                expected_height: height,
                actual_width: buffer.width(),
                actual_height: buffer.height(),
            });
        }
        if !collector.push(buffer.into_raw(), duration)? {
            break;
        }
    }
    if collector.frames.is_empty() {
        return Err(RasterDecodeError::UnknownFormat);
    }
    Ok(AnimatedImage {
        format,
        width,
        height,
        loops,
        frames: collector.frames,
        truncated: collector.truncated,
    })
}

// ------------------------------------------------------------------ APNG

fn decode_apng(bytes: &[u8], max_bytes: usize) -> Result<AnimatedImage, RasterDecodeError> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits { bytes: MAX_DECODED_RGBA_BYTES },
    );
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(crate::PngDecodeError::from)?;
    let (width, height) = (reader.info().width, reader.info().height);
    checked_rgba_len(width, height)?;
    let animation = reader.info().animation_control().copied();
    let Some(animation) = animation else {
        return decode_still(bytes);
    };
    // Without an fcTL before IDAT the default image is not part of the animation.
    let skip_default_image = reader.info().frame_control.is_none();
    let loops = if animation.num_plays == 0 {
        AnimationLoops::Infinite
    } else {
        AnimationLoops::Finite(animation.num_plays)
    };
    let buffer_size = reader
        .output_buffer_size()
        .ok_or(RgbaImageError::BufferLengthOverflow { width, height })?;
    let mut raw = vec![0_u8; buffer_size];
    let mut canvas = vec![0_u8; checked_rgba_len(width, height)?];
    let mut collector = Collector::new(width, height, max_bytes);
    let total = animation.num_frames as usize + usize::from(skip_default_image);

    for index in 0..total {
        let output = match reader.next_frame(&mut raw) {
            Ok(output) => output,
            Err(_) if !collector.frames.is_empty() => {
                collector.truncated = true;
                break;
            }
            Err(error) => return Err(crate::PngDecodeError::from(error).into()),
        };
        if skip_default_image && index == 0 {
            continue;
        }
        let control = reader.info().frame_control.unwrap_or_default();
        let (frame_width, frame_height) = (output.width, output.height);
        let (x0, y0) = (control.x_offset, control.y_offset);
        if u64::from(x0) + u64::from(frame_width) > u64::from(width)
            || u64::from(y0) + u64::from(frame_height) > u64::from(height)
        {
            return Err(RasterDecodeError::MetadataMismatch {
                expected_width: width,
                expected_height: height,
                actual_width: x0.saturating_add(frame_width),
                actual_height: y0.saturating_add(frame_height),
            });
        }
        let source = rgba_rows(&raw[..output.buffer_size()], output.color_type)?;

        // First frame: "previous" disposal behaves as "background".
        let dispose = if collector.frames.is_empty() && control.dispose_op == png::DisposeOp::Previous {
            png::DisposeOp::Background
        } else {
            control.dispose_op
        };
        let saved = (dispose == png::DisposeOp::Previous).then(|| canvas.clone());

        let canvas_stride = width as usize * 4;
        let frame_stride = frame_width as usize * 4;
        for row in 0..frame_height as usize {
            let dst_start = (y0 as usize + row) * canvas_stride + x0 as usize * 4;
            let src_start = row * frame_stride;
            let dst = &mut canvas[dst_start..dst_start + frame_stride];
            let src = &source[src_start..src_start + frame_stride];
            match control.blend_op {
                png::BlendOp::Source => dst.copy_from_slice(src),
                png::BlendOp::Over => {
                    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                        blend_over(d, s);
                    }
                }
            }
        }

        let duration = apng_delay_ms(control.delay_num, control.delay_den);
        let pushed = collector.push(canvas.clone(), duration)?;

        match dispose {
            png::DisposeOp::None => {}
            png::DisposeOp::Background => {
                for row in 0..frame_height as usize {
                    let dst_start = (y0 as usize + row) * canvas_stride + x0 as usize * 4;
                    canvas[dst_start..dst_start + frame_stride].fill(0);
                }
            }
            png::DisposeOp::Previous => {
                if let Some(saved) = saved {
                    canvas = saved;
                }
            }
        }
        if !pushed {
            break;
        }
    }
    if collector.frames.is_empty() {
        return Err(RasterDecodeError::UnknownFormat);
    }
    Ok(AnimatedImage {
        format: RasterImageFormat::Png,
        width,
        height,
        loops,
        frames: collector.frames,
        truncated: collector.truncated,
    })
}

fn apng_delay_ms(numerator: u16, denominator: u16) -> u32 {
    // A zero denominator means 1/100 s units.
    let denominator = if denominator == 0 { 100 } else { u64::from(denominator) };
    ((u64::from(numerator) * 1000 + denominator / 2) / denominator).min(u64::from(u32::MAX)) as u32
}

/// Straight-alpha "over": `dst = src over dst`.
fn blend_over(dst: &mut [u8], src: &[u8]) {
    let sa = u32::from(src[3]);
    if sa == 255 {
        dst.copy_from_slice(src);
        return;
    }
    if sa == 0 {
        return;
    }
    let da = u32::from(dst[3]);
    // Alpha scaled by 255 to keep the arithmetic integral.
    let out_a255 = sa * 255 + da * (255 - sa);
    if out_a255 == 0 {
        dst.fill(0);
        return;
    }
    for channel in 0..3 {
        let numerator = u32::from(src[channel]) * sa * 255 + u32::from(dst[channel]) * da * (255 - sa);
        dst[channel] = ((numerator + out_a255 / 2) / out_a255).min(255) as u8;
    }
    dst[3] = ((out_a255 + 127) / 255).min(255) as u8;
}

fn rgba_rows(decoded: &[u8], color_type: png::ColorType) -> Result<Vec<u8>, RasterDecodeError> {
    Ok(match color_type {
        png::ColorType::Rgba => decoded.to_vec(),
        png::ColorType::Rgb => decoded
            .chunks_exact(3)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect(),
        png::ColorType::Grayscale => decoded.iter().flat_map(|&value| [value, value, value, 255]).collect(),
        png::ColorType::GrayscaleAlpha => decoded
            .chunks_exact(2)
            .flat_map(|pixel| [pixel[0], pixel[0], pixel[0], pixel[1]])
            .collect(),
        png::ColorType::Indexed => {
            return Err(crate::PngDecodeError::UnsupportedColorType { color_type }.into());
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        rgba.iter().copied().cycle().take((width * height * 4) as usize).collect()
    }

    fn animated(frames: &[(u32, u32)], loops: AnimationLoops) -> AnimatedImage {
        AnimatedImage {
            format: RasterImageFormat::Gif,
            width: 1,
            height: 1,
            loops,
            frames: frames
                .iter()
                .map(|&(_, ms)| AnimationFrame {
                    image: RgbaImage::try_new(1, 1, vec![0, 0, 0, 255]).unwrap(),
                    duration_ms: ms,
                })
                .collect(),
            truncated: false,
        }
    }

    #[test]
    fn timeline_loops_forever_and_clamps_short_delays() {
        let image = animated(&[(0, 200), (1, 0)], AnimationLoops::Infinite);
        assert_eq!(image.loop_duration_ms(), 300);
        assert_eq!(image.frame_at(0).index, 0);
        assert_eq!(image.frame_at(199).index, 0);
        assert_eq!(image.frame_at(200).index, 1);
        assert_eq!(image.frame_at(300).index, 0);
        assert_eq!(image.frame_at(200).next_change_ms, Some(100));
    }

    #[test]
    fn finite_animation_stops_on_the_last_frame() {
        let image = animated(&[(0, 100), (1, 100)], AnimationLoops::Finite(2));
        assert_eq!(image.frame_at(399).index, 1);
        assert!(!image.frame_at(399).finished);
        let end = image.frame_at(400);
        assert_eq!((end.index, end.finished, end.next_change_ms), (1, true, None));
    }

    #[test]
    fn gif_two_frames_decode_with_delays_and_loop() {
        // 1x1 GIF89a, two frames (red then green), delay 20 and 30 cs, loop forever.
        let mut gif = b"GIF89a\x01\0\x01\0\x80\x00\0".to_vec();
        gif.extend_from_slice(&[255, 0, 0, 0, 255, 0]); // global colour table
        gif.extend_from_slice(b"!\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00");
        for (delay, index) in [(20_u8, 0_u8), (30, 1)] {
            gif.extend_from_slice(&[0x21, 0xf9, 0x04, 0x00, delay, 0, 0, 0]);
            gif.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
            // LZW: min code size 2, one data sub-block with clear, index, end.
            let data = if index == 0 { [0x44_u8, 0x01] } else { [0x4c, 0x01] };
            gif.extend_from_slice(&[0x02, 0x02, data[0], data[1], 0x00]);
        }
        gif.push(0x3b);
        assert!(is_animated_image(&gif));
        let decoded = decode_animated_image(&gif).unwrap();
        assert_eq!(decoded.frames.len(), 2);
        assert_eq!(decoded.loops, AnimationLoops::Infinite);
        assert_eq!(decoded.frames[0].duration_ms, 200);
        assert_eq!(decoded.frames[1].duration_ms, 300);
        assert_eq!(&decoded.frames[0].image.rgba, &[255, 0, 0, 255]);
        assert_eq!(&decoded.frames[1].image.rgba, &[0, 255, 0, 255]);
    }

    #[test]
    fn apng_frames_are_composited_with_blend_and_dispose() {
        // 2x1 canvas. Frame 0: opaque red full canvas, dispose none.
        // Frame 1: 1x1 half-transparent blue at x=1, blend over.
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.set_frame_delay(1, 10).unwrap();
        writer.write_image_data(&solid(2, 1, [255, 0, 0, 255])).unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(1, 0).unwrap();
        writer.set_blend_op(png::BlendOp::Over).unwrap();
        writer.set_frame_delay(2, 10).unwrap();
        writer.write_image_data(&[0, 0, 255, 128]).unwrap();
        writer.finish().unwrap();

        assert!(is_animated_image(&bytes));
        let decoded = decode_animated_image(&bytes).unwrap();
        assert_eq!(decoded.format, RasterImageFormat::Png);
        assert_eq!(decoded.frames.len(), 2);
        assert_eq!(decoded.loops, AnimationLoops::Infinite);
        assert_eq!(decoded.frames[0].duration_ms, 100);
        assert_eq!(decoded.frames[1].duration_ms, 200);
        let second = &decoded.frames[1].image.rgba;
        assert_eq!(&second[0..4], &[255, 0, 0, 255]);
        // half-transparent blue over opaque red
        assert!(second[2] > 100 && second[0] > 100 && second[3] == 255);
    }

    #[test]
    fn still_images_become_one_frame() {
        let png = crate::encode_png_rgba8(1, 1, &[1, 2, 3, 255]).unwrap();
        assert!(!is_animated_image(&png.bytes));
        let decoded = decode_animated_image(&png.bytes).unwrap();
        assert_eq!(decoded.frames.len(), 1);
        assert!(!decoded.is_animated());
    }

    #[test]
    fn blend_over_matches_hand_computed_values() {
        let mut dst = [255, 0, 0, 255];
        blend_over(&mut dst, &[0, 0, 255, 128]);
        assert_eq!(dst[3], 255);
        assert!((i32::from(dst[0]) - 127).abs() <= 1 && (i32::from(dst[2]) - 128).abs() <= 1);
        let mut empty = [0, 0, 0, 0];
        blend_over(&mut empty, &[10, 20, 30, 128]);
        assert_eq!(empty, [10, 20, 30, 128]);
    }
}
