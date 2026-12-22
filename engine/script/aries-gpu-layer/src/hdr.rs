//! HDR video to SDR sRGB: detection, tone-map curve, GLSL and CPU versions.
//!
//! Aries composes the page in SDR sRGB. A video tagged PQ (SMPTE ST 2084, HDR10)
//! or HLG (ARIB STD-B67) and/or BT.2020 primaries therefore has to be converted
//! before it is shown. One definition of the math lives here and is used twice:
//!
//! - `TONE_MAP_GLSL`: the fragment shader functions of the GPU path
//!   (`aries-webgl/src/video.rs`, after the YCbCr to R'G'B' step).
//! - `ToneMapper`: the CPU path (`aries-video`), used for software-decoded
//!   frames, read-backs (`drawImage(video)`, screenshots, capture) and
//!   WebCodecs frames. It takes 16-bit RGBA from the scaler and writes RGBA8.
//!
//! The Rust functions mirror the GLSL ones line by line, and the tests below
//! pin the numbers both must give.
//!
//! Pipeline per pixel (all in light relative to SDR reference white, 203 nits):
//! 1. EOTF: PQ gives absolute nits; HLG gives scene light that the HLG system
//!    gamma (1.2 at a 1000 nit display) turns into display light.
//! 2. Roll-off on luminance: identity up to 75 % of the output range, then a
//!    smooth extended-Reinhard shoulder that reaches exactly the output
//!    maximum at the stream's peak. Channels are scaled by the same factor, so
//!    hue is kept.
//! 3. BT.2020 to BT.709 primaries; out-of-gamut colors move toward their own
//!    luminance (negative channels to 0, channels above the maximum to 1).
//! 4. sRGB encoding.
//!
//! Streams that are SDR but carry BT.2020 primaries get steps 3 and 4 only
//! (decoded with a 2.4 power law).
//!
//! Limits: static metadata only (no HDR10+ or Dolby Vision dynamic metadata,
//! no Dolby Vision profile 5 reshaping); BT.2020 constant-luminance streams are
//! treated like non-constant-luminance ones.

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
};

/// Reference white of BT.2408 in nits: SDR white lands here when HDR is mapped.
pub const SDR_WHITE_NITS: f32 = 203.0;
/// Peak of the PQ signal.
pub const PQ_PEAK_NITS: f32 = 10_000.0;
/// Nominal peak of an HLG display (BT.2100) and the HLG system gamma input.
pub const HLG_PEAK_NITS: f32 = 1000.0;
/// PQ peak assumed when the stream carries no light-level metadata.
pub const DEFAULT_PQ_PEAK_NITS: f32 = 1000.0;
/// Part of the output range that the curve leaves untouched.
pub const KNEE: f32 = 0.75;
/// Largest output headroom (multiple of SDR white) the layer can carry. The
/// window ring buffers are 8-bit sRGB, so this stays 1.0 until the layer
/// path carries a float format.
pub const OUTPUT_HEADROOM_CAP: f32 = 1.0;
/// Headroom `constrained` allows on a display that reports HDR.
pub const CONSTRAINED_HEADROOM: f32 = 2.0;

/// FFmpeg `AVColorPrimaries::AVCOL_PRI_BT2020`.
pub const AVCOL_PRI_BT2020: i32 = 9;
/// FFmpeg `AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084`.
pub const AVCOL_TRC_SMPTE2084: i32 = 16;
/// FFmpeg `AVColorTransferCharacteristic::AVCOL_TRC_ARIB_STD_B67`.
pub const AVCOL_TRC_ARIB_STD_B67: i32 = 18;

const BT709_LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
const BT2020_LUMA: [f32; 3] = [0.2627, 0.6780, 0.0593];
const BT2020_TO_BT709: [[f32; 3]; 3] = [
    [1.6605, -0.5876, -0.0728],
    [-0.1246, 1.1329, -0.0083],
    [-0.0182, -0.1006, 1.1187],
];
/// HLG system gamma minus one at a 1000 nit display (gamma 1.2).
const HLG_OOTF_EXPONENT: f32 = 0.2;

/// Transfer function of a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Transfer {
    /// BT.709, sRGB, BT.2020 SDR and anything untagged.
    #[default]
    Sdr,
    /// SMPTE ST 2084.
    Pq,
    /// ARIB STD-B67.
    Hlg,
}

/// What the decoded stream says about its colors.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct HdrInfo {
    pub transfer: Transfer,
    /// BT.2020 primaries.
    pub wide_gamut: bool,
    /// Brightest nit level of the content (MaxCLL, else the mastering
    /// display's peak, else 1000 for PQ). Unused for SDR and HLG.
    pub peak_nits: f32,
}

impl HdrInfo {
    pub const SDR: HdrInfo = HdrInfo { transfer: Transfer::Sdr, wide_gamut: false, peak_nits: 0.0 };

    /// From FFmpeg's `color_trc` and `color_primaries` numbers and the peak
    /// light level (`None` when the stream has no metadata).
    pub fn from_av(trc: i32, primaries: i32, peak_nits: Option<f32>) -> Self {
        let transfer = match trc {
            AVCOL_TRC_SMPTE2084 => Transfer::Pq,
            AVCOL_TRC_ARIB_STD_B67 => Transfer::Hlg,
            _ => Transfer::Sdr,
        };
        let peak_nits = match transfer {
            Transfer::Pq => peak_nits
                .filter(|peak| peak.is_finite() && *peak > 0.0)
                .unwrap_or(DEFAULT_PQ_PEAK_NITS)
                .clamp(SDR_WHITE_NITS, PQ_PEAK_NITS),
            Transfer::Hlg => HLG_PEAK_NITS,
            Transfer::Sdr => 0.0,
        };
        Self { transfer, wide_gamut: primaries == AVCOL_PRI_BT2020, peak_nits }
    }

    /// True for PQ and HLG.
    pub fn is_hdr(&self) -> bool {
        self.transfer != Transfer::Sdr
    }

    /// True when the picture needs any conversion before it is shown as sRGB.
    pub fn needs_conversion(&self) -> bool {
        tone_mapping_enabled() && (self.is_hdr() || self.wide_gamut)
    }
}

/// Tone mapping is on unless `ARIES_HDR_TONEMAP=0` (the picture is then shown
/// as the decoder produced it, which looks washed out for PQ and HLG).
pub fn tone_mapping_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("ARIES_HDR_TONEMAP").map_or(true, |value| value != "0"))
}

// ---------------------------------------------------------------------------
// CSS dynamic-range-limit and the display's answer
// ---------------------------------------------------------------------------

/// Computed value of the CSS `dynamic-range-limit` property.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum DynamicRangeLimit {
    /// `standard`: HDR content is shown as SDR.
    Standard = 0,
    /// `constrained` (earlier drafts: `constrained-high`): a limited headroom.
    ConstrainedHigh = 1,
    /// `no-limit`, the initial value.
    #[default]
    NoLimit = 2,
}

impl DynamicRangeLimit {
    /// Parses a computed value: `standard`, `constrained`, `constrained-high`,
    /// `no-limit`, or `dynamic-range-limit-mix(<kw> <pct>%, <kw> <pct>%)`. A
    /// mix is approximated by the nearest of the three keywords: all no-limit
    /// is `NoLimit`, all standard is `Standard`, anything between is
    /// `ConstrainedHigh`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        match text.as_str() {
            "standard" => return Some(Self::Standard),
            "constrained" | "constrained-high" => return Some(Self::ConstrainedHigh),
            "no-limit" => return Some(Self::NoLimit),
            _ => {}
        }
        let inner = text.strip_prefix("dynamic-range-limit-mix(")?.strip_suffix(')')?;
        let (mut standard, mut no_limit, mut other) = (0.0f32, 0.0f32, 0.0f32);
        for part in inner.split(',') {
            let mut words = part.split_whitespace();
            let keyword = words.next()?;
            let percent: f32 = words.next()?.strip_suffix('%')?.parse().ok()?;
            if words.next().is_some() || !(0.0..=100.0).contains(&percent) {
                return None;
            }
            match keyword {
                "standard" => standard += percent,
                "no-limit" => no_limit += percent,
                "constrained" | "constrained-high" => other += percent,
                _ => return None,
            }
        }
        let total = standard + no_limit + other;
        if total <= 0.0 {
            return None;
        }
        Some(if no_limit >= total - 0.5 {
            Self::NoLimit
        } else if standard >= total - 0.5 {
            Self::Standard
        } else {
            Self::ConstrainedHigh
        })
    }

    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Standard,
            1 => Self::ConstrainedHigh,
            _ => Self::NoLimit,
        }
    }
}

/// The limit of one video element, shared between the page thread (writer)
/// and a decoder thread (reader).
#[derive(Clone, Debug)]
pub struct RangeLimitHandle(Arc<AtomicU8>);

impl Default for RangeLimitHandle {
    fn default() -> Self {
        Self(Arc::new(AtomicU8::new(DynamicRangeLimit::NoLimit as u8)))
    }
}

impl RangeLimitHandle {
    pub fn set(&self, limit: DynamicRangeLimit) {
        self.0.store(limit as u8, Ordering::Relaxed);
    }

    pub fn get(&self) -> DynamicRangeLimit {
        DynamicRangeLimit::from_u8(self.0.load(Ordering::Relaxed))
    }
}

static DISPLAY_SUPPORTS_HDR: AtomicBool = AtomicBool::new(false);
static OUTPUT_IS_HDR: AtomicBool = AtomicBool::new(false);
static DISPLAY_HEADROOM_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

/// Called by the window when it knows the display path. `display_supports_hdr`
/// is true when the monitor and the OS compositor are in an HDR mode;
/// `output_is_hdr` is true only when the swapchain really presents an HDR
/// format and the page compositor writes into it; `headroom` is the peak
/// white as a multiple of SDR white.
pub fn set_display_hdr(display_supports_hdr: bool, output_is_hdr: bool, headroom: f32) {
    DISPLAY_SUPPORTS_HDR.store(display_supports_hdr, Ordering::Relaxed);
    OUTPUT_IS_HDR.store(output_is_hdr, Ordering::Relaxed);
    let headroom = if headroom.is_finite() { headroom.max(1.0) } else { 1.0 };
    DISPLAY_HEADROOM_BITS.store(headroom.to_bits(), Ordering::Relaxed);
}

/// The answer for `matchMedia('(dynamic-range: high)')` and
/// `(video-dynamic-range: high)`: true only when the display is in an HDR mode
/// and the output path really presents HDR. Defaults to false (standard).
pub fn reports_high_dynamic_range() -> bool {
    DISPLAY_SUPPORTS_HDR.load(Ordering::Relaxed) && OUTPUT_IS_HDR.load(Ordering::Relaxed)
}

/// Output headroom (multiple of SDR white) for a limit, from explicit inputs.
pub fn headroom_for(limit: DynamicRangeLimit, reports_high: bool, display_headroom: f32, cap: f32) -> f32 {
    let display = if display_headroom.is_finite() { display_headroom.max(1.0) } else { 1.0 };
    let wanted = if !reports_high {
        1.0
    } else {
        match limit {
            DynamicRangeLimit::Standard => 1.0,
            DynamicRangeLimit::ConstrainedHigh => display.min(CONSTRAINED_HEADROOM),
            DynamicRangeLimit::NoLimit => display,
        }
    };
    wanted.min(cap.max(1.0))
}

/// Output headroom for a limit on this machine right now.
pub fn effective_headroom(limit: DynamicRangeLimit) -> f32 {
    headroom_for(
        limit,
        reports_high_dynamic_range(),
        f32::from_bits(DISPLAY_HEADROOM_BITS.load(Ordering::Relaxed)),
        OUTPUT_HEADROOM_CAP,
    )
}

// ---------------------------------------------------------------------------
// Transfer functions
// ---------------------------------------------------------------------------

const PQ_M1: f32 = 0.159_301_76; // 2610 / 16384
const PQ_M2: f32 = 78.84375; // 2523 / 4096 * 128
const PQ_C1: f32 = 0.835_937_5; // 3424 / 4096
const PQ_C2: f32 = 18.851_562; // 2413 / 4096 * 32
const PQ_C3: f32 = 18.6875; // 2392 / 4096 * 32
const HLG_A: f32 = 0.178_832_77;
const HLG_B: f32 = 0.284_668_92;
const HLG_C: f32 = 0.559_910_7;

/// PQ code (0..1) to absolute nits (0..10000).
pub fn pq_eotf(code: f32) -> f32 {
    let power = code.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    let numerator = (power - PQ_C1).max(0.0);
    let denominator = (PQ_C2 - PQ_C3 * power).max(1e-6);
    (numerator / denominator).powf(1.0 / PQ_M1) * PQ_PEAK_NITS
}

/// Absolute nits to PQ code. Used by tests and for checking metadata.
pub fn pq_inverse_eotf(nits: f32) -> f32 {
    let y = (nits / PQ_PEAK_NITS).clamp(0.0, 1.0).powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

/// HLG signal (0..1) to scene light (0..1).
pub fn hlg_inverse_oetf(signal: f32) -> f32 {
    let signal = signal.clamp(0.0, 1.0);
    if signal <= 0.5 {
        signal * signal / 3.0
    } else {
        (((signal - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

/// sRGB encoding of linear light (clamped to 0..1).
pub fn srgb_encode(linear: f32) -> f32 {
    let linear = linear.clamp(0.0, 1.0);
    if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Pulls `rgb` toward the gray of luminance `luma` just far enough that every
/// channel is in `0..=max`.
fn fit_gamut(rgb: [f32; 3], luma: f32, max: f32) -> [f32; 3] {
    let luma = luma.clamp(0.0, max);
    let mut out = rgb;
    let low = out[0].min(out[1]).min(out[2]);
    if low < 0.0 {
        let t = -low / (luma - low).max(1e-6);
        out = out.map(|value| value + t * (luma - value));
    }
    let high = out[0].max(out[1]).max(out[2]);
    if high > max {
        let t = (high - max) / (high - luma).max(1e-6);
        out = out.map(|value| value + t * (luma - value));
    }
    out.map(|value| value.clamp(0.0, max))
}

// ---------------------------------------------------------------------------
// The tone map
// ---------------------------------------------------------------------------

/// A tone map for one stream and one output headroom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneMap {
    pub transfer: Transfer,
    pub wide_gamut: bool,
    /// Brightest input light, in multiples of SDR white (at least `headroom`).
    pub peak: f32,
    /// Brightest output light, in multiples of SDR white.
    pub headroom: f32,
}

impl ToneMap {
    pub fn new(info: &HdrInfo, headroom: f32) -> Self {
        let headroom = if headroom.is_finite() { headroom.max(1.0) } else { 1.0 };
        let peak = match info.transfer {
            Transfer::Sdr => headroom,
            Transfer::Pq | Transfer::Hlg => (info.peak_nits / SDR_WHITE_NITS).max(headroom),
        };
        // PQ and HLG are defined with BT.2020 primaries; a stream that tags
        // them otherwise is treated the same way (the GLSL does the same).
        let wide_gamut = info.wide_gamut || info.is_hdr();
        Self { transfer: info.transfer, wide_gamut, peak, headroom }
    }

    /// For the shader: 0 = no conversion (use no tone map), 1 = SDR with wide
    /// gamut, 2 = PQ, 3 = HLG.
    pub fn shader_mode(&self) -> i32 {
        match (self.transfer, self.wide_gamut) {
            (Transfer::Sdr, false) => 0,
            (Transfer::Sdr, true) => 1,
            (Transfer::Pq, _) => 2,
            (Transfer::Hlg, _) => 3,
        }
    }

    /// One channel of the EOTF: code (0..1) to light in multiples of SDR
    /// white (HLG: scene light, before the system gamma).
    pub fn eotf_channel(&self, code: f32) -> f32 {
        match self.transfer {
            Transfer::Sdr => code.clamp(0.0, 1.0).powf(2.4),
            Transfer::Pq => pq_eotf(code) / SDR_WHITE_NITS,
            Transfer::Hlg => hlg_inverse_oetf(code),
        }
    }

    /// Display light from per-channel EOTF output (applies the HLG system
    /// gamma, a no-op for the others).
    pub fn display_light(&self, decoded: [f32; 3]) -> [f32; 3] {
        if self.transfer != Transfer::Hlg {
            return decoded;
        }
        let scene_luma = dot(decoded, BT2020_LUMA).max(1e-6);
        let gain = HLG_PEAK_NITS * scene_luma.powf(HLG_OOTF_EXPONENT) / SDR_WHITE_NITS;
        decoded.map(|value| value * gain)
    }

    /// The luminance curve: identity up to the knee, then a smooth shoulder
    /// that reaches `headroom` at `peak`.
    pub fn roll_off(&self, x: f32) -> f32 {
        let headroom = self.headroom;
        let knee = KNEE * headroom;
        if self.peak <= headroom || x <= knee {
            return x.min(headroom);
        }
        let span = headroom - knee;
        let u = (x - knee) / span;
        let w = (self.peak - knee) / span;
        let s = u * (1.0 + u / (w * w)) / (1.0 + u);
        (knee + span * s).min(headroom)
    }

    /// From display light (multiples of SDR white, in the stream's primaries)
    /// to linear BT.709 inside `0..=headroom`.
    pub fn map_light(&self, light: [f32; 3]) -> [f32; 3] {
        let luma_weights = if self.wide_gamut { BT2020_LUMA } else { BT709_LUMA };
        let luma = dot(light, luma_weights);
        let scaled = if luma > 1e-6 {
            let factor = self.roll_off(luma) / luma;
            light.map(|value| value * factor)
        } else {
            light
        };
        let rgb = if self.wide_gamut {
            [
                dot(BT2020_TO_BT709[0], scaled),
                dot(BT2020_TO_BT709[1], scaled),
                dot(BT2020_TO_BT709[2], scaled),
            ]
        } else {
            scaled
        };
        fit_gamut(rgb, dot(rgb, BT709_LUMA), self.headroom)
    }

    /// Non-linear R'G'B' of the stream (0..1) to sRGB-encoded SDR (0..1).
    pub fn map(&self, code: [f32; 3]) -> [f32; 3] {
        let decoded = [
            self.eotf_channel(code[0]),
            self.eotf_channel(code[1]),
            self.eotf_channel(code[2]),
        ];
        let linear = self.map_light(self.display_light(decoded));
        // The window buffers are SDR sRGB, so the range is normalised by the
        // headroom (1.0 today, see `OUTPUT_HEADROOM_CAP`).
        linear.map(|value| srgb_encode(value / self.headroom))
    }
}

// ---------------------------------------------------------------------------
// CPU path
// ---------------------------------------------------------------------------

const EOTF_LUT_LEN: usize = 4096;
const ENCODE_LUT_LEN: usize = 8192;

/// A `ToneMap` with lookup tables, for converting whole pictures.
pub struct ToneMapper {
    map: ToneMap,
    eotf: Vec<f32>,
    encode: Vec<u8>,
}

impl ToneMapper {
    pub fn new(map: ToneMap) -> Self {
        let eotf = (0..EOTF_LUT_LEN)
            .map(|index| map.eotf_channel(index as f32 / (EOTF_LUT_LEN - 1) as f32))
            .collect();
        let encode = (0..ENCODE_LUT_LEN)
            .map(|index| {
                let linear = index as f32 / (ENCODE_LUT_LEN - 1) as f32;
                (srgb_encode(linear) * 255.0 + 0.5) as u8
            })
            .collect();
        Self { map, eotf, encode }
    }

    pub fn tone_map(&self) -> &ToneMap {
        &self.map
    }

    /// One pixel of 16-bit R'G'B' to sRGB8.
    pub fn map_pixel(&self, rgb16: [u16; 3]) -> [u8; 3] {
        let decoded = rgb16.map(|value| self.eotf[usize::from(value >> 4)]);
        let linear = self.map.map_light(self.map.display_light(decoded));
        linear.map(|value| {
            let index = (value / self.map.headroom * (ENCODE_LUT_LEN - 1) as f32 + 0.5) as usize;
            self.encode[index.min(ENCODE_LUT_LEN - 1)]
        })
    }

    /// Converts a little-endian RGBA64 picture (`stride` bytes per row, as the
    /// scaler writes it) to packed RGBA8. `None` when the buffer is too short.
    pub fn convert_rgba64le(&self, source: &[u8], stride: usize, width: usize, height: usize) -> Option<Vec<u8>> {
        if width == 0 || height == 0 || stride < width.checked_mul(8)? {
            return None;
        }
        let needed = stride.checked_mul(height - 1)?.checked_add(width * 8)?;
        if source.len() < needed {
            return None;
        }
        let mut out = vec![0u8; width.checked_mul(height)?.checked_mul(4)?];
        let convert_rows = |first_row: usize, rows: &mut [u8]| {
            for (index, output) in rows.chunks_exact_mut(width * 4).enumerate() {
                let start = (first_row + index) * stride;
                let input = &source[start..start + width * 8];
                for (pixel, target) in input.chunks_exact(8).zip(output.chunks_exact_mut(4)) {
                    let channel = |at: usize| u16::from_le_bytes([pixel[at], pixel[at + 1]]);
                    let [r, g, b] = self.map_pixel([channel(0), channel(2), channel(4)]);
                    target.copy_from_slice(&[r, g, b, 255]);
                }
            }
        };
        // Big pictures (more than one megapixel) are split over a few threads.
        let workers = if width * height >= (1 << 20) {
            std::thread::available_parallelism().map_or(1, |count| count.get()).clamp(1, 4)
        } else {
            1
        };
        if workers == 1 {
            convert_rows(0, &mut out);
        } else {
            let rows_per_worker = height.div_ceil(workers);
            std::thread::scope(|scope| {
                for (index, chunk) in out.chunks_mut(rows_per_worker * width * 4).enumerate() {
                    let convert_rows = &convert_rows;
                    scope.spawn(move || convert_rows(index * rows_per_worker, chunk));
                }
            });
        }
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// GPU path
// ---------------------------------------------------------------------------

/// GLSL ES 3.00 functions. They need no uniforms; the caller passes the mode
/// (`ToneMap::shader_mode`, 1..=3), the peak and the headroom. Input is the
/// clamped non-linear R'G'B' of the stream, output is sRGB-encoded SDR.
pub const TONE_MAP_GLSL: &str = "
float aries_pq_eotf(float e) {
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float p = pow(clamp(e, 0.0, 1.0), 1.0 / m2);
    float num = max(p - c1, 0.0);
    float den = max(c2 - c3 * p, 1e-6);
    return pow(num / den, 1.0 / m1) * 10000.0;
}
float aries_hlg_inverse_oetf(float e) {
    e = clamp(e, 0.0, 1.0);
    return e <= 0.5 ? e * e / 3.0 : (exp((e - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
}
float aries_srgb_encode(float v) {
    v = clamp(v, 0.0, 1.0);
    return v <= 0.0031308 ? 12.92 * v : 1.055 * pow(v, 1.0 / 2.4) - 0.055;
}
float aries_roll_off(float x, float peak, float headroom) {
    float knee = 0.75 * headroom;
    if (peak <= headroom || x <= knee) {
        return min(x, headroom);
    }
    float span = headroom - knee;
    float u = (x - knee) / span;
    float w = (peak - knee) / span;
    float s = u * (1.0 + u / (w * w)) / (1.0 + u);
    return min(knee + span * s, headroom);
}
vec3 aries_fit_gamut(vec3 rgb, float luma, float maxv) {
    luma = clamp(luma, 0.0, maxv);
    float low = min(rgb.r, min(rgb.g, rgb.b));
    if (low < 0.0) {
        rgb += (-low / max(luma - low, 1e-6)) * (vec3(luma) - rgb);
    }
    float high = max(rgb.r, max(rgb.g, rgb.b));
    if (high > maxv) {
        rgb += ((high - maxv) / max(high - luma, 1e-6)) * (vec3(luma) - rgb);
    }
    return clamp(rgb, 0.0, maxv);
}
vec3 aries_hdr_to_srgb(vec3 code, int mode, float peak, float headroom) {
    vec3 light;
    if (mode == 2) {
        light = vec3(aries_pq_eotf(code.r), aries_pq_eotf(code.g), aries_pq_eotf(code.b)) / 203.0;
    } else if (mode == 3) {
        vec3 scene = vec3(aries_hlg_inverse_oetf(code.r), aries_hlg_inverse_oetf(code.g), aries_hlg_inverse_oetf(code.b));
        float ys = max(dot(scene, vec3(0.2627, 0.6780, 0.0593)), 1e-6);
        light = scene * (1000.0 * pow(ys, 0.2) / 203.0);
    } else {
        light = pow(clamp(code, 0.0, 1.0), vec3(2.4));
    }
    // Primaries: modes 1 to 3 all carry BT.2020 here; the caller uses mode 0
    // (no call) for plain BT.709 SDR. PQ or HLG in BT.709 primaries is rare
    // and is treated as BT.2020.
    float luma = dot(light, vec3(0.2627, 0.6780, 0.0593));
    if (luma > 1e-6) {
        light *= aries_roll_off(luma, peak, headroom) / luma;
    }
    vec3 rgb = vec3(
        dot(vec3(1.6605, -0.5876, -0.0728), light),
        dot(vec3(-0.1246, 1.1329, -0.0083), light),
        dot(vec3(-0.0182, -0.1006, 1.1187), light));
    rgb = aries_fit_gamut(rgb, dot(rgb, vec3(0.2126, 0.7152, 0.0722)), headroom);
    rgb /= headroom;
    return vec3(aries_srgb_encode(rgb.r), aries_srgb_encode(rgb.g), aries_srgb_encode(rgb.b));
}
";

#[cfg(test)]
mod tests {
    use super::*;

    fn pq_stream(peak: f32) -> ToneMap {
        ToneMap::new(&HdrInfo::from_av(AVCOL_TRC_SMPTE2084, AVCOL_PRI_BT2020, Some(peak)), 1.0)
    }

    fn hlg_stream() -> ToneMap {
        ToneMap::new(&HdrInfo::from_av(AVCOL_TRC_ARIB_STD_B67, AVCOL_PRI_BT2020, None), 1.0)
    }

    #[test]
    fn detects_pq_hlg_and_bt2020() {
        let pq = HdrInfo::from_av(16, 9, None);
        assert_eq!(pq.transfer, Transfer::Pq);
        assert!(pq.wide_gamut && pq.is_hdr());
        assert_eq!(pq.peak_nits, DEFAULT_PQ_PEAK_NITS);
        let hlg = HdrInfo::from_av(18, 9, Some(4000.0));
        assert_eq!(hlg.transfer, Transfer::Hlg);
        assert_eq!(hlg.peak_nits, HLG_PEAK_NITS);
        let sdr = HdrInfo::from_av(1, 1, None);
        assert_eq!(sdr, HdrInfo { transfer: Transfer::Sdr, wide_gamut: false, peak_nits: 0.0 });
        let wide_sdr = HdrInfo::from_av(14, 9, None);
        assert!(!wide_sdr.is_hdr() && wide_sdr.wide_gamut);
    }

    #[test]
    fn pq_peak_comes_from_metadata_and_is_clamped() {
        assert_eq!(HdrInfo::from_av(16, 9, Some(4000.0)).peak_nits, 4000.0);
        assert_eq!(HdrInfo::from_av(16, 9, Some(50.0)).peak_nits, SDR_WHITE_NITS);
        assert_eq!(HdrInfo::from_av(16, 9, Some(f32::NAN)).peak_nits, DEFAULT_PQ_PEAK_NITS);
        assert_eq!(HdrInfo::from_av(16, 9, Some(1e9)).peak_nits, PQ_PEAK_NITS);
    }

    #[test]
    fn pq_curve_matches_the_standard() {
        assert_eq!(pq_eotf(0.0), 0.0);
        assert!((pq_eotf(1.0) - 10_000.0).abs() < 1.0);
        // BT.2408: reference white 203 nits is about 58 % signal.
        assert!((pq_inverse_eotf(203.0) - 0.58).abs() < 0.01);
        for nits in [0.5f32, 10.0, 100.0, 203.0, 1000.0, 4000.0] {
            let back = pq_eotf(pq_inverse_eotf(nits));
            assert!((back - nits).abs() / nits < 0.01, "{nits} came back as {back}");
        }
    }

    #[test]
    fn hlg_curve_matches_the_standard() {
        assert_eq!(hlg_inverse_oetf(0.0), 0.0);
        assert!((hlg_inverse_oetf(0.5) - 1.0 / 12.0).abs() < 1e-6);
        assert!((hlg_inverse_oetf(1.0) - 1.0).abs() < 1e-3);
    }

    #[test]
    fn black_stays_black_and_peak_becomes_white() {
        for stream in [pq_stream(1000.0), hlg_stream()] {
            let black = stream.map([0.0; 3]);
            assert!(black.iter().all(|value| *value < 1e-4), "{black:?}");
            let code = if stream.transfer == Transfer::Pq { pq_inverse_eotf(stream.peak * SDR_WHITE_NITS) } else { 1.0 };
            let white = stream.map([code; 3]);
            assert!(white.iter().all(|value| (*value - 1.0).abs() < 2e-3), "{white:?}");
        }
    }

    #[test]
    fn sdr_white_in_hdr_stays_bright_but_below_peak() {
        let stream = pq_stream(1000.0);
        let code = pq_inverse_eotf(SDR_WHITE_NITS);
        let [r, g, b] = stream.map([code; 3]);
        for value in [r, g, b] {
            assert!((0.88..0.99).contains(&value), "{value}");
        }
        // Gray stays gray.
        assert!((r - g).abs() < 1e-3 && (g - b).abs() < 1e-3);
    }

    #[test]
    fn roll_off_is_identity_below_the_knee_monotonic_and_bounded() {
        let stream = pq_stream(1000.0);
        assert_eq!(stream.roll_off(0.5), 0.5);
        assert_eq!(stream.roll_off(KNEE), KNEE);
        let mut previous = 0.0;
        let mut x = 0.0;
        while x < 12.0 {
            let y = stream.roll_off(x);
            assert!(y >= previous - 1e-6 && y <= 1.0 + 1e-6, "x {x} y {y}");
            previous = y;
            x += 0.01;
        }
        assert!((stream.roll_off(stream.peak) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn output_is_always_in_range_even_for_extreme_colors() {
        for stream in [pq_stream(1000.0), pq_stream(10_000.0), hlg_stream()] {
            let steps = [0.0f32, 0.1, 0.3, 0.5, 0.7, 0.9, 1.0];
            for r in steps {
                for g in steps {
                    for b in steps {
                        for value in stream.map([r, g, b]) {
                            assert!((0.0..=1.0).contains(&value) && value.is_finite(), "{r} {g} {b} -> {value}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wide_gamut_green_is_pulled_into_range_and_stays_greenish() {
        let stream = ToneMap::new(&HdrInfo::from_av(AVCOL_TRC_SMPTE2084, AVCOL_PRI_BT2020, None), 1.0);
        let code = pq_inverse_eotf(100.0);
        let [r, g, b] = stream.map([0.0, code, 0.0]);
        assert!(g > r && g > b);
        assert!(r >= 0.0 && b >= 0.0);
    }

    #[test]
    fn sdr_with_bt709_primaries_is_not_touched_by_the_shader_path() {
        let info = HdrInfo::from_av(1, 1, None);
        assert_eq!(ToneMap::new(&info, 1.0).shader_mode(), 0);
        assert_eq!(ToneMap::new(&HdrInfo::from_av(14, 9, None), 1.0).shader_mode(), 1);
        assert_eq!(pq_stream(1000.0).shader_mode(), 2);
        assert_eq!(hlg_stream().shader_mode(), 3);
    }

    #[test]
    fn parses_dynamic_range_limit() {
        assert_eq!(DynamicRangeLimit::parse("standard"), Some(DynamicRangeLimit::Standard));
        assert_eq!(DynamicRangeLimit::parse(" No-Limit "), Some(DynamicRangeLimit::NoLimit));
        assert_eq!(DynamicRangeLimit::parse("constrained"), Some(DynamicRangeLimit::ConstrainedHigh));
        assert_eq!(DynamicRangeLimit::parse("constrained-high"), Some(DynamicRangeLimit::ConstrainedHigh));
        assert_eq!(
            DynamicRangeLimit::parse("dynamic-range-limit-mix(standard 100%, no-limit 0%)"),
            Some(DynamicRangeLimit::Standard)
        );
        assert_eq!(
            DynamicRangeLimit::parse("dynamic-range-limit-mix(standard 30%, no-limit 70%)"),
            Some(DynamicRangeLimit::ConstrainedHigh)
        );
        assert_eq!(DynamicRangeLimit::parse("high"), None);
        assert_eq!(DynamicRangeLimit::parse("dynamic-range-limit-mix(standard 120%)"), None);
        assert_eq!(DynamicRangeLimit::default(), DynamicRangeLimit::NoLimit);
    }

    #[test]
    fn headroom_follows_limit_and_display() {
        use DynamicRangeLimit::*;
        // Standard display path: always 1.
        for limit in [Standard, ConstrainedHigh, NoLimit] {
            assert_eq!(headroom_for(limit, false, 4.0, 8.0), 1.0);
        }
        assert_eq!(headroom_for(Standard, true, 4.0, 8.0), 1.0);
        assert_eq!(headroom_for(ConstrainedHigh, true, 4.0, 8.0), CONSTRAINED_HEADROOM);
        assert_eq!(headroom_for(ConstrainedHigh, true, 1.5, 8.0), 1.5);
        assert_eq!(headroom_for(NoLimit, true, 4.0, 8.0), 4.0);
        // The 8-bit layer buffers cap it.
        assert_eq!(headroom_for(NoLimit, true, 4.0, OUTPUT_HEADROOM_CAP), 1.0);
    }

    #[test]
    fn display_reports_standard_unless_hdr_output_is_real() {
        // Tests share process globals, so this one test owns them.
        assert!(!reports_high_dynamic_range());
        set_display_hdr(true, false, 4.0);
        assert!(!reports_high_dynamic_range(), "an HDR monitor with an SDR output path is standard");
        set_display_hdr(false, true, 4.0);
        assert!(!reports_high_dynamic_range());
        set_display_hdr(true, true, 4.0);
        assert!(reports_high_dynamic_range());
        assert_eq!(effective_headroom(DynamicRangeLimit::NoLimit), OUTPUT_HEADROOM_CAP);
        set_display_hdr(false, false, 1.0);
        assert!(!reports_high_dynamic_range());
    }

    #[test]
    fn range_limit_handle_is_shared() {
        let handle = RangeLimitHandle::default();
        let other = handle.clone();
        assert_eq!(handle.get(), DynamicRangeLimit::NoLimit);
        other.set(DynamicRangeLimit::Standard);
        assert_eq!(handle.get(), DynamicRangeLimit::Standard);
    }

    #[test]
    fn lookup_tables_agree_with_the_direct_math() {
        for stream in [pq_stream(1000.0), hlg_stream()] {
            let mapper = ToneMapper::new(stream);
            for code in [0u16, 3000, 12_000, 24_000, 37_000, 50_000, 65_535] {
                let direct = stream.map([f32::from(code) / 65_535.0; 3]);
                let table = mapper.map_pixel([code; 3]);
                for (a, b) in direct.iter().zip(table) {
                    assert!((a * 255.0 - f32::from(b)).abs() <= 3.0, "{code}: {a} vs {b}");
                }
            }
        }
    }

    #[test]
    fn converts_a_padded_rgba64_picture() {
        let mapper = ToneMapper::new(pq_stream(1000.0));
        let (width, height, stride) = (3usize, 2usize, 32usize);
        let mut source = vec![0u8; stride * height];
        for y in 0..height {
            for x in 0..width {
                let value = if x == 2 { 65_535u16 } else { 0 };
                let at = y * stride + x * 8;
                for channel in 0..3 {
                    source[at + channel * 2..at + channel * 2 + 2].copy_from_slice(&value.to_le_bytes());
                }
                source[at + 6..at + 8].copy_from_slice(&65_535u16.to_le_bytes());
            }
        }
        let out = mapper.convert_rgba64le(&source, stride, width, height).expect("converted");
        assert_eq!(out.len(), width * height * 4);
        assert_eq!(&out[0..4], &[0, 0, 0, 255]);
        // 10000 nit code on a 1000 nit stream is far above the peak: white.
        assert_eq!(&out[8..12], &[255, 255, 255, 255]);
        assert_eq!(&out[12 + 8..12 + 12], &[255, 255, 255, 255]);
    }

    #[test]
    fn rejects_short_buffers() {
        let mapper = ToneMapper::new(hlg_stream());
        assert!(mapper.convert_rgba64le(&[0; 15], 16, 2, 1).is_none());
        assert!(mapper.convert_rgba64le(&[0; 64], 8, 2, 1).is_none());
        assert!(mapper.convert_rgba64le(&[], 0, 0, 0).is_none());
    }

    #[test]
    fn glsl_uses_the_same_constants_as_the_rust_math() {
        for text in [
            "0.1593017578125",
            "78.84375",
            "0.8359375",
            "18.8515625",
            "18.6875",
            "0.55991073",
            "0.17883277",
            "0.28466892",
            "0.2627, 0.6780, 0.0593",
            "1.6605, -0.5876, -0.0728",
            "-0.1246, 1.1329, -0.0083",
            "-0.0182, -0.1006, 1.1187",
            "203.0",
        ] {
            assert!(TONE_MAP_GLSL.contains(text), "{text}");
        }
        assert!((PQ_M1 - 2610.0 / 16384.0).abs() < 1e-7);
        assert!((PQ_M2 - 2523.0 / 4096.0 * 128.0).abs() < 1e-4);
        assert!((PQ_C1 - 3424.0 / 4096.0).abs() < 1e-7);
        assert!((PQ_C2 - 2413.0 / 4096.0 * 32.0).abs() < 1e-5);
        assert!((PQ_C3 - 2392.0 / 4096.0 * 32.0).abs() < 1e-5);
    }
}
