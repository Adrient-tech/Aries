//! JPEG XL stills, animations, progressive (truncated) streams, HDR and ICC.
//!
//! Decoding is done by the pure Rust `jxl-oxide` crate. Every picture is
//! rendered into sRGB by the decoder's colour management (`moxcms` handles
//! embedded ICC profiles and non-sRGB primaries). HDR images (PQ or HLG) are
//! rendered to linear sRGB and tone mapped here, the same way the AVIF path
//! shows HDR on an SDR display: 1.0 is SDR reference white (203 nits), values
//! above a knee are rolled off smoothly so highlights keep detail.

use jxl_oxide::{
    AllocTracker, EnumColourEncoding, InitializeResult, JxlImage, Render, RenderingIntent,
};

use crate::MAX_DECODED_RGBA_BYTES;
use crate::rgba::checked_rgba_len;

/// Memory the decoder may allocate for one image (planar f32 buffers are
/// larger than the final RGBA8 buffer).
const DECODER_ALLOC_LIMIT: usize = MAX_DECODED_RGBA_BYTES * 8;
/// SDR reference white in nits (ITU-R BT.2408).
const SDR_WHITE_NITS: f32 = 203.0;
/// Linear level where the HDR roll-off starts.
const TONE_KNEE: f32 = 0.75;

const CODESTREAM_SIGNATURE: [u8; 2] = [0xFF, 0x0A];
const CONTAINER_SIGNATURE: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
];

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct JxlError(pub(crate) String);

pub(crate) type JxlResult<T> = Result<T, JxlError>;

fn fail<T>(message: impl Into<String>) -> JxlResult<T> {
    Err(JxlError(message.into()))
}

fn wrap<E: std::fmt::Display>(error: E) -> JxlError {
    JxlError(error.to_string())
}

/// Bare codestream (`FF 0A`) or ISO BMFF-style container signature box.
pub(crate) fn is_jxl(bytes: &[u8]) -> bool {
    bytes.starts_with(&CODESTREAM_SIGNATURE) || bytes.starts_with(&CONTAINER_SIGNATURE)
}

/// Decoder state after the image header: the image plus the bytes not yet fed.
struct Opened<'a> {
    image: JxlImage,
    rest: &'a [u8],
}

fn init(bytes: &[u8]) -> JxlResult<Opened<'_>> {
    let mut uninit = JxlImage::builder()
        .alloc_tracker(AllocTracker::with_limit(DECODER_ALLOC_LIMIT))
        .build_uninit();
    let mut rest = bytes;
    loop {
        let consumed = uninit.feed_bytes(rest).map_err(wrap)?;
        rest = &rest[consumed.min(rest.len())..];
        match uninit.try_init().map_err(wrap)? {
            InitializeResult::Initialized(image) => return Ok(Opened { image, rest }),
            InitializeResult::NeedMoreData(next) => {
                if rest.is_empty() || consumed == 0 {
                    return fail("JPEG XL data ends inside the image header");
                }
                uninit = next;
            }
        }
    }
}

/// Feeds the remaining bytes. A stream that ends early is kept: its decoded
/// part can still be rendered (progressive display).
fn feed_rest(image: &mut JxlImage, mut rest: &[u8]) -> JxlResult<()> {
    while !rest.is_empty() {
        let consumed = image.feed_bytes(rest).map_err(wrap)?;
        if consumed == 0 {
            break;
        }
        rest = &rest[consumed.min(rest.len())..];
    }
    // An unfinished trailing box is not an error for display purposes.
    let _ = image.finalize();
    Ok(())
}

fn open_full(bytes: &[u8]) -> JxlResult<JxlImage> {
    let Opened { mut image, rest } = init(bytes)?;
    feed_rest(&mut image, rest)?;
    configure_output(&mut image);
    Ok(image)
}

/// Whether the image is HDR (PQ or HLG) and so needs tone mapping.
fn is_hdr(image: &JxlImage) -> bool {
    image.hdr_type().is_some()
}

fn configure_output(image: &mut JxlImage) {
    let intent = RenderingIntent::Relative;
    // HDR keeps linear light so the roll-off below sees real luminance; SDR
    // (including ICC tagged images) goes straight to sRGB.
    let target = if is_hdr(image) {
        EnumColourEncoding::srgb_linear(intent)
    } else {
        EnumColourEncoding::srgb(intent)
    };
    image.request_color_encoding(target);
}

fn dimensions(image: &JxlImage) -> JxlResult<(u32, u32)> {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return fail("JPEG XL image has no pixels");
    }
    checked_rgba_len(width, height).map_err(wrap)?;
    Ok((width, height))
}

/// Width and height with the file's orientation applied, from the header only.
pub(crate) fn probe(bytes: &[u8]) -> JxlResult<(u32, u32)> {
    let Opened { image, .. } = init(bytes)?;
    dimensions(&image)
}

/// Header-only check: does the file declare an animation?
pub(crate) fn is_animated(bytes: &[u8]) -> bool {
    init(bytes).is_ok_and(|opened| opened.image.image_header().metadata.animation.is_some())
}

// ------------------------------------------------------------ colour

/// Smooth roll-off of linear luminance above [`TONE_KNEE`]; identity below.
fn roll_off(luma: f32) -> f32 {
    if luma <= TONE_KNEE {
        luma
    } else {
        let room = 1.0 - TONE_KNEE;
        TONE_KNEE + room * (1.0 - (-(luma - TONE_KNEE) / room).exp())
    }
}

/// Tone maps one linear sRGB-primaries pixel (1.0 = SDR white) into 0..=1,
/// keeping hue by scaling all channels with the luminance ratio.
fn tone_map(rgb: [f32; 3]) -> [f32; 3] {
    let rgb = rgb.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let luma = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
    if luma <= TONE_KNEE && rgb.iter().all(|v| *v <= 1.0) {
        return rgb;
    }
    let scale = if luma > 0.0 { roll_off(luma) / luma } else { 1.0 };
    let mapped = rgb.map(|v| v * scale);
    // Very saturated highlights can still exceed 1 after the luminance
    // scale; pull them toward the mapped luminance instead of clipping one
    // channel.
    let peak = mapped.iter().copied().fold(0.0_f32, f32::max);
    if peak > 1.0 {
        let target = roll_off(luma);
        let t = ((peak - 1.0) / (peak - target).max(f32::EPSILON)).clamp(0.0, 1.0);
        return mapped.map(|v| v + (target - v) * t);
    }
    mapped
}

fn linear_to_srgb(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    if value <= 0.003_130_8 {
        12.92 * value
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn to_u8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Converts a rendered frame to straight RGBA8.
fn frame_to_rgba(image: &JxlImage, render: &Render) -> JxlResult<(u32, u32, Vec<u8>)> {
    let buffer = render.image_all_channels();
    let (width, height, channels) = (buffer.width(), buffer.height(), buffer.channels());
    let color = render.color_channels().len();
    if color != 1 && color != 3 {
        return fail(format!("JPEG XL frame has {color} colour channels"));
    }
    let (Ok(w32), Ok(h32)) = (u32::try_from(width), u32::try_from(height)) else {
        return fail("JPEG XL frame is too large");
    };
    let rgba_len = checked_rgba_len(w32, h32).map_err(wrap)?;
    let samples = buffer.buf();
    if channels < color
        || samples.len() != width.saturating_mul(height).saturating_mul(channels)
    {
        return fail("JPEG XL frame buffer has an unexpected size");
    }
    let metadata = &image.image_header().metadata;
    let alpha_channel = metadata
        .ec_info
        .iter()
        .position(|info| info.is_alpha())
        .map(|index| color + index)
        .filter(|index| *index < channels);
    let premultiplied = metadata
        .ec_info
        .iter()
        .find(|info| info.is_alpha())
        .is_some_and(|info| info.alpha_associated() == Some(true));
    let hdr_scale = is_hdr(image).then(|| {
        (metadata.tone_mapping.intensity_target / SDR_WHITE_NITS).clamp(0.25, 64.0)
    });

    let mut out = Vec::with_capacity(rgba_len);
    for pixel in samples.chunks_exact(channels) {
        let alpha = alpha_channel.map_or(1.0, |index| pixel[index].clamp(0.0, 1.0));
        let mut rgb = if color == 1 {
            [pixel[0]; 3]
        } else {
            [pixel[0], pixel[1], pixel[2]]
        };
        if premultiplied && alpha > 0.0 {
            rgb = rgb.map(|v| v / alpha);
        }
        let rgb = match hdr_scale {
            Some(scale) => tone_map(rgb.map(|v| v * scale)).map(linear_to_srgb),
            None => rgb,
        };
        out.extend_from_slice(&[to_u8(rgb[0]), to_u8(rgb[1]), to_u8(rgb[2]), to_u8(alpha)]);
    }
    Ok((w32, h32, out))
}

// ------------------------------------------------------------ decoding

/// First picture. A stream cut short is shown as far as it was decoded.
pub(crate) fn decode_still(bytes: &[u8]) -> JxlResult<(u32, u32, Vec<u8>)> {
    let mut image = open_full(bytes)?;
    dimensions(&image)?;
    let render = if image.num_loaded_keyframes() > 0 {
        image.render_frame(0).map_err(wrap)?
    } else {
        image.render_loading_frame().map_err(wrap)?
    };
    frame_to_rgba(&image, &render)
}

pub(crate) struct Sequence {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// RGBA pixels and display time in milliseconds for each frame.
    pub(crate) frames: Vec<(Vec<u8>, u32)>,
    /// Plays requested by the file; 0 means forever.
    pub(crate) loops: u32,
    pub(crate) truncated: bool,
}

fn ticks_to_ms(ticks: u32, numerator: u32, denominator: u32) -> u32 {
    if numerator == 0 {
        return 0;
    }
    let ms = u64::from(ticks) * 1000 * u64::from(denominator) / u64::from(numerator);
    u32::try_from(ms).unwrap_or(u32::MAX)
}

/// Every displayed frame of an animation, composited to the full canvas.
pub(crate) fn decode_sequence(
    bytes: &[u8],
    max_decoded_bytes: usize,
    max_frames: usize,
) -> JxlResult<Sequence> {
    let image = open_full(bytes)?;
    let (width, height) = dimensions(&image)?;
    let frame_bytes = checked_rgba_len(width, height).map_err(wrap)?;
    let Some(animation) = image.image_header().metadata.animation.as_ref() else {
        return fail("JPEG XL file has no animation");
    };
    let (numerator, denominator, loops) = (
        animation.tps_numerator,
        animation.tps_denominator,
        animation.num_loops,
    );
    let available = image.num_loaded_keyframes();
    let mut truncated = !image.is_loading_done();
    let mut frames = Vec::new();
    let mut total = 0_usize;
    for index in 0..available {
        let Some(next_total) = total.checked_add(frame_bytes) else {
            truncated = true;
            break;
        };
        if frames.len() >= max_frames || next_total > max_decoded_bytes.max(frame_bytes) {
            truncated = true;
            break;
        }
        let render = match image.render_frame(index) {
            Ok(render) => render,
            Err(error) if frames.is_empty() => return Err(wrap(error)),
            Err(_) => {
                truncated = true;
                break;
            }
        };
        let (w, h, rgba) = frame_to_rgba(&image, &render)?;
        if (w, h) != (width, height) {
            return fail("JPEG XL animation frame does not match the canvas size");
        }
        total = next_total;
        frames.push((rgba, ticks_to_ms(render.duration(), numerator, denominator)));
    }
    if frames.is_empty() {
        return fail("JPEG XL animation has no complete frame");
    }
    Ok(Sequence {
        width,
        height,
        frames,
        loops,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2x2 lossless RGBA, 8 bit sRGB, bare codestream (made with libjxl 0.11
    /// `JxlEncoder`, lossless; decoded back with libjxl to these pixels).
    const STILL_2X2_RGBA: [u8; 48] = [
        0xff, 0x0a, 0x08, 0x10, 0xb0, 0x12, 0x08, 0x10, 0x10, 0x00, 0x90, 0x00, 0x4b, 0x18, 0x8b,
        0x15, 0x0a, 0xa5, 0x01, 0xdd, 0x4d, 0x05, 0x41, 0xfd, 0x75, 0x01, 0x21, 0x00, 0xd0, 0x1f,
        0xfb, 0xb7, 0xf5, 0x4a, 0x7f, 0x35, 0xaf, 0xc8, 0xe6, 0xa1, 0x5f, 0x92, 0xc1, 0xdb, 0xfa,
        0x47, 0x49, 0x00,
    ];
    const STILL_2X2_PIXELS: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
    ];

    /// 1x1 two-frame animation: red for 20 ticks then green for 30 ticks at
    /// 1000 ticks per second, loop forever.
    const ANIMATION_1X1: [u8; 48] = [
        0xff, 0x0a, 0x00, 0x10, 0xc1, 0x00, 0xd6, 0x04, 0x08, 0x10, 0x20, 0x05, 0x00, 0x00, 0x30,
        0x00, 0x4b, 0x18, 0x8b, 0x15, 0xc2, 0x49, 0x41, 0x1e, 0x40, 0xa4, 0x7f, 0x7f, 0x08, 0x10,
        0xa0, 0x47, 0x00, 0x00, 0x30, 0x00, 0x4b, 0x18, 0x8b, 0x15, 0xc2, 0x49, 0x41, 0x1e, 0xc0,
        0xd1, 0x5f, 0x7f,
    ];

    /// 2x1 lossless RGB (no alpha): (10,20,30) and (200,100,50).
    const RGB_2X1: [u8; 33] = [
        0xff, 0x0a, 0x00, 0x70, 0x10, 0x09, 0x08, 0x04, 0x01, 0x00, 0x54, 0x00, 0x4b, 0x18, 0x8b,
        0x15, 0xc2, 0x09, 0xec, 0x98, 0x14, 0x76, 0x81, 0x10, 0x00, 0x42, 0xe7, 0xa3, 0xc2, 0x67,
        0x68, 0x91, 0x0c,
    ];

    #[test]
    fn signatures_are_recognised() {
        assert!(is_jxl(&STILL_2X2_RGBA));
        assert!(is_jxl(&CONTAINER_SIGNATURE));
        assert!(!is_jxl(b"\xff\xd8\xff\xe0"));
        assert!(!is_jxl(b""));
    }

    #[test]
    fn probe_reads_dimensions_from_the_header() {
        assert_eq!(probe(&STILL_2X2_RGBA).unwrap(), (2, 2));
        assert_eq!(probe(&ANIMATION_1X1).unwrap(), (1, 1));
        assert_eq!(probe(&RGB_2X1).unwrap(), (2, 1));
        assert!(probe(&STILL_2X2_RGBA[..3]).is_err());
    }

    #[test]
    fn still_decodes_to_exact_straight_rgba() {
        let (width, height, rgba) = decode_still(&STILL_2X2_RGBA).unwrap();
        assert_eq!((width, height), (2, 2));
        assert_eq!(rgba, STILL_2X2_PIXELS);
        let (_, _, rgb) = decode_still(&RGB_2X1).unwrap();
        assert_eq!(rgb, [10, 20, 30, 255, 200, 100, 50, 255]);
    }

    #[test]
    fn animation_reports_frames_delays_and_loops() {
        assert!(is_animated(&ANIMATION_1X1));
        assert!(!is_animated(&STILL_2X2_RGBA));
        let sequence = decode_sequence(&ANIMATION_1X1, 1 << 20, 16).unwrap();
        assert_eq!((sequence.width, sequence.height), (1, 1));
        assert_eq!(sequence.loops, 0);
        assert!(!sequence.truncated);
        assert_eq!(
            sequence.frames,
            vec![(vec![255, 0, 0, 255], 20), (vec![0, 255, 0, 255], 30)]
        );
    }

    #[test]
    fn animation_stops_at_the_frame_budget() {
        let sequence = decode_sequence(&ANIMATION_1X1, 1 << 20, 1).unwrap();
        assert_eq!(sequence.frames.len(), 1);
        assert!(sequence.truncated);
        let sequence = decode_sequence(&ANIMATION_1X1, 4, 16).unwrap();
        assert_eq!(sequence.frames.len(), 1);
        assert!(sequence.truncated);
    }

    #[test]
    fn truncated_stream_never_panics() {
        for len in 0..STILL_2X2_RGBA.len() {
            let _ = probe(&STILL_2X2_RGBA[..len]);
            let _ = decode_still(&STILL_2X2_RGBA[..len]);
        }
        for len in 0..ANIMATION_1X1.len() {
            let _ = decode_sequence(&ANIMATION_1X1[..len], 1 << 20, 16);
        }
    }

    #[test]
    fn tone_map_keeps_sdr_and_rolls_off_highlights() {
        assert_eq!(tone_map([0.25, 0.5, 0.1]), [0.25, 0.5, 0.1]);
        assert_eq!(tone_map([f32::NAN, -1.0, 0.0]), [0.0, 0.0, 0.0]);
        let bright = tone_map([4.0, 4.0, 4.0]);
        assert!(bright.iter().all(|v| (TONE_KNEE..=1.0).contains(v)));
        let brighter = tone_map([40.0, 40.0, 40.0]);
        assert!(brighter[0] > bright[0] && brighter[0] <= 1.0);
        // Hue survives: a saturated highlight stays ordered and in range.
        let red = tone_map([8.0, 0.5, 0.2]);
        assert!(red.iter().all(|v| (0.0..=1.0001).contains(v)));
        assert!(red[0] > red[1] && red[1] > red[2]);
    }

    #[test]
    fn srgb_encoding_round_trips_the_anchor_points() {
        assert_eq!(to_u8(linear_to_srgb(0.0)), 0);
        assert_eq!(to_u8(linear_to_srgb(1.0)), 255);
        assert!((127..=128).contains(&to_u8(linear_to_srgb(0.214_041))));
    }

    #[test]
    fn tick_conversion_uses_the_declared_rate() {
        assert_eq!(ticks_to_ms(20, 1000, 1), 20);
        assert_eq!(ticks_to_ms(30, 100, 1), 300);
        assert_eq!(ticks_to_ms(5, 0, 1), 0);
    }
}
