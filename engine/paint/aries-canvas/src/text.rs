//! Canvas 2D text: real fonts, real shaping, real outlines.
//!
//! Text is shaped by Parley (fontique picks the font, HarfRust shapes) and each glyph becomes a
//! vector outline with skrifa, or an embedded color bitmap for emoji fonts. This module only
//! produces geometry and metrics; [`crate::draw`] rasterizes it.
//!
//! The Linux behaviour of the reference engine at device scale 1 is reproduced:
//! - glyph advances are rounded to whole pixels unless `textRendering` is `geometricPrecision`
//!   (no subpixel positioning), kerning and other shaping offsets stay fractional;
//! - glyphs are hinted with the light (slight) target at the device pixel size, and their
//!   origins are rounded to the device pixel grid, when the transform is a uniform scale plus
//!   translation and the device size is at most 256 px (larger glyphs are drawn as paths);
//! - synthetic italic shears by 1/4, synthetic bold widens the outline by `size / 24`;
//! - small caps that the font lacks are synthesized from capitals at 70 % size.

use std::cell::RefCell;
use std::sync::Arc;

use parley::{
    BaseDirection, FontContext, FontFamily, FontFeature, FontFeatures, FontStyle, FontWeight,
    FontWidth, LayoutContext, PositionedLayoutItem, TextStyle, setting::Tag,
};
use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    bitmap::{BitmapData, BitmapStrikes, Origin},
    instance::{LocationRef, NormalizedCoord, Size},
    metrics::{GlyphMetrics, Metrics},
    outline::{DrawSettings, HintingInstance, HintingOptions, OutlinePen, SmoothMode},
    raw::TableProvider,
};

use crate::font::{FontSlant, ParsedFont};
use crate::types::DEFAULT_FONT;

/// Largest device glyph size drawn from hinted outlines; larger text is drawn as paths.
pub const MAX_GLYPH_MASK_SIZE: f32 = 256.0;
/// Synthesized small capitals use capitals at this fraction of the font size.
const SMALL_CAPS_SCALE: f32 = 0.7;
/// Horizontal shear of synthetic italic/oblique (x += shear * y, y up).
const SYNTHETIC_ITALIC_SHEAR: f32 = 0.25;
/// Synthetic bold widens outlines by the font size divided by this.
const SYNTHETIC_BOLD_DIVISOR: f32 = 24.0;

macro_rules! keyword_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? } default $default:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum $name {
            #[default]
            $default,
            $($variant),+
        }

        impl $name {
            pub fn parse(value: &str) -> Option<Self> {
                Some(match value {
                    _ if value == Self::$default.as_str() => Self::$default,
                    $($text => Self::$variant,)+
                    _ => return None,
                })
            }

            pub fn as_str(self) -> &'static str {
                match self {
                    Self::$default => keyword_enum!(@default $name),
                    $(Self::$variant => $text,)+
                }
            }
        }
    };
    (@default TextBaseline) => { "alphabetic" };
    (@default TextAlign) => { "start" };
    (@default TextDirection) => { "inherit" };
    (@default FontKerning) => { "auto" };
    (@default FontVariantCaps) => { "normal" };
    (@default TextRendering) => { "auto" };
    (@default FontStretch) => { "normal" };
}

keyword_enum!(TextBaseline {
    Top => "top",
    Hanging => "hanging",
    Middle => "middle",
    Ideographic => "ideographic",
    Bottom => "bottom",
} default Alphabetic);

keyword_enum!(TextAlign {
    End => "end",
    Left => "left",
    Right => "right",
    Center => "center",
} default Start);

keyword_enum!(TextDirection {
    Ltr => "ltr",
    Rtl => "rtl",
} default Inherit);

keyword_enum!(FontKerning {
    Normal => "normal",
    None => "none",
} default Auto);

keyword_enum!(FontVariantCaps {
    SmallCaps => "small-caps",
    AllSmallCaps => "all-small-caps",
    PetiteCaps => "petite-caps",
    AllPetiteCaps => "all-petite-caps",
    Unicase => "unicase",
    TitlingCaps => "titling-caps",
} default Normal);

keyword_enum!(TextRendering {
    OptimizeSpeed => "optimizeSpeed",
    OptimizeLegibility => "optimizeLegibility",
    GeometricPrecision => "geometricPrecision",
} default Auto);

keyword_enum!(FontStretch {
    UltraCondensed => "ultra-condensed",
    ExtraCondensed => "extra-condensed",
    Condensed => "condensed",
    SemiCondensed => "semi-condensed",
    SemiExpanded => "semi-expanded",
    Expanded => "expanded",
    ExtraExpanded => "extra-expanded",
    UltraExpanded => "ultra-expanded",
} default Normal);

impl FontStretch {
    pub fn percent(self) -> f32 {
        match self {
            Self::UltraCondensed => 50.0,
            Self::ExtraCondensed => 62.5,
            Self::Condensed => 75.0,
            Self::SemiCondensed => 87.5,
            Self::Normal => 100.0,
            Self::SemiExpanded => 112.5,
            Self::Expanded => 125.0,
            Self::ExtraExpanded => 150.0,
            Self::UltraExpanded => 200.0,
        }
    }

    /// The keyword for a `font-stretch` percentage from the `font` shorthand, if any.
    pub fn from_percent(percent: f32) -> Self {
        [
            Self::UltraCondensed,
            Self::ExtraCondensed,
            Self::Condensed,
            Self::SemiCondensed,
            Self::SemiExpanded,
            Self::Expanded,
            Self::ExtraExpanded,
            Self::UltraExpanded,
        ]
        .into_iter()
        .find(|stretch| stretch.percent() == percent)
        .unwrap_or(Self::Normal)
    }
}

impl TextBaseline {
    /// Distance (px, positive = down) from this baseline to the alphabetic baseline.
    fn offset_to_alphabetic(self, m: &FontBaselines) -> f32 {
        match self {
            Self::Top => m.em_ascent,
            Self::Hanging => m.hanging,
            Self::Middle => (m.em_ascent - m.em_descent) / 2.0,
            Self::Alphabetic => 0.0,
            Self::Ideographic => -m.ideographic,
            Self::Bottom => -m.em_descent,
        }
    }
}

/// One path element of a text outline, in canvas user space (y down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OutlineElement {
    MoveTo([f32; 2]),
    LineTo([f32; 2]),
    QuadTo([f32; 2], [f32; 2]),
    CubicTo([f32; 2], [f32; 2], [f32; 2]),
    Close,
}

/// Everything `fillText`, `strokeText` and `measureText` need to know about one string.
#[derive(Clone, Copy, Debug)]
pub struct TextRequest<'a> {
    pub text: &'a str,
    pub font: &'a ParsedFont,
    pub x: f64,
    pub y: f64,
    pub align: TextAlign,
    pub baseline: TextBaseline,
    /// Resolved by the caller; `Inherit` is treated as left-to-right.
    pub direction: TextDirection,
    /// `letterSpacing` in px.
    pub letter_spacing: f32,
    /// `wordSpacing` in px.
    pub word_spacing: f32,
    pub kerning: FontKerning,
    /// `fontStretch`; `Normal` defers to the stretch in the `font` shorthand.
    pub stretch: FontStretch,
    pub caps: FontVariantCaps,
    pub rendering: TextRendering,
    /// `maxWidth` argument of fillText/strokeText, if any.
    pub max_width: Option<f64>,
    /// Current transform `[a, b, c, d, e, f]`; identity for `measureText`.
    pub ctm: [f64; 6],
}

impl<'a> TextRequest<'a> {
    pub fn new(text: &'a str, font: &'a ParsedFont) -> Self {
        Self {
            text,
            font,
            x: 0.0,
            y: 0.0,
            align: TextAlign::Start,
            baseline: TextBaseline::Alphabetic,
            direction: TextDirection::Inherit,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            kerning: FontKerning::Auto,
            stretch: FontStretch::Normal,
            caps: FontVariantCaps::Normal,
            rendering: TextRendering::Auto,
            max_width: None,
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        }
    }
}

/// Full `TextMetrics`, measured relative to the request's `textAlign`/`textBaseline` anchor.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextMetrics {
    pub width: f64,
    pub actual_bounding_box_left: f64,
    pub actual_bounding_box_right: f64,
    pub font_bounding_box_ascent: f64,
    pub font_bounding_box_descent: f64,
    pub actual_bounding_box_ascent: f64,
    pub actual_bounding_box_descent: f64,
    pub em_height_ascent: f64,
    pub em_height_descent: f64,
    pub hanging_baseline: f64,
    pub alphabetic_baseline: f64,
    pub ideographic_baseline: f64,
}

/// A color bitmap glyph (emoji), straight RGBA8, placed in user space.
#[derive(Clone, Debug)]
pub struct GlyphBitmap {
    pub rgba: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    /// `[x, y, width, height]` in user space.
    pub rect: [f64; 4],
}

/// Positioned glyph geometry plus metrics.
#[derive(Clone, Debug, Default)]
pub struct TextOutline {
    /// Outline in canvas user space with the anchor at `(request.x, request.y)`.
    pub elements: Vec<OutlineElement>,
    /// Color bitmap glyphs, drawn after the outlines.
    pub bitmaps: Vec<GlyphBitmap>,
    pub metrics: TextMetrics,
    /// Horizontal scale already applied to fit `maxWidth` (1.0 when not squeezed).
    pub width_scale: f64,
    /// Synthetic bold: outlines are widened by this stroke width (user units), 0 when none.
    pub embolden: f32,
    /// True when outlines were hinted and placed on the device grid (glyph-mask rendering);
    /// false when they must be drawn as ordinary paths.
    pub glyph_masks: bool,
}

struct Shaping {
    fonts: FontContext,
    layouts: LayoutContext<()>,
}

thread_local! {
    // Font discovery and shaper caches are expensive; share one set per script thread.
    static SHAPING: RefCell<Option<Shaping>> = const { RefCell::new(None) };
}

fn with_shaping<R>(run: impl FnOnce(&mut Shaping) -> R) -> R {
    SHAPING.with(|cell| {
        let mut cell = cell.borrow_mut();
        let shaping = cell.get_or_insert_with(|| Shaping {
            fonts: FontContext::new(),
            layouts: LayoutContext::new(),
        });
        run(shaping)
    })
}

/// ASCII whitespace becomes a plain space (HTML canvas text preparation algorithm).
fn prepare_text(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\t' | '\n' | '\u{000C}' | '\r' => ' ',
            c => c,
        })
        .collect()
}

struct PenCollector {
    elements: Vec<OutlineElement>,
    /// Glyph origin in user space.
    origin_x: f64,
    origin_y: f64,
    /// Font units drawn per user unit (1 for unhinted outlines at the user size,
    /// device scale for outlines hinted at the device size).
    scale: f64,
    /// Extra horizontal squeeze from `maxWidth`.
    squeeze: f64,
    /// Horizontal shear for synthetic italics.
    shear: f32,
}

impl PenCollector {
    /// Font space is y-up; canvas space is y-down.
    fn map(&self, x: f32, y: f32) -> [f32; 2] {
        let x = f64::from(x + y * self.shear) / self.scale * self.squeeze;
        let y = f64::from(y) / self.scale;
        [(self.origin_x + x) as f32, (self.origin_y - y) as f32]
    }
}

impl OutlinePen for PenCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.elements.push(OutlineElement::MoveTo(p));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.elements.push(OutlineElement::LineTo(p));
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (c, p) = (self.map(cx0, cy0), self.map(x, y));
        self.elements.push(OutlineElement::QuadTo(c, p));
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (a, b, p) = (self.map(cx0, cy0), self.map(cx1, cy1), self.map(x, y));
        self.elements.push(OutlineElement::CubicTo(a, b, p));
    }
    fn close(&mut self) {
        self.elements.push(OutlineElement::Close);
    }
}

fn feature(tag: &[u8; 4], value: u16) -> FontFeature {
    FontFeature::new(Tag::new(tag), value)
}

fn caps_feature_tags(caps: FontVariantCaps) -> &'static [&'static [u8; 4]] {
    match caps {
        FontVariantCaps::Normal => &[],
        FontVariantCaps::SmallCaps => &[b"smcp"],
        FontVariantCaps::AllSmallCaps => &[b"smcp", b"c2sc"],
        FontVariantCaps::PetiteCaps => &[b"pcap"],
        FontVariantCaps::AllPetiteCaps => &[b"pcap", b"c2pc"],
        FontVariantCaps::Unicase => &[b"unic"],
        FontVariantCaps::TitlingCaps => &[b"titl"],
    }
}

fn font_features(request: &TextRequest<'_>, native_caps: bool) -> Vec<FontFeature> {
    let mut features = Vec::new();
    match request.kerning {
        FontKerning::None => features.push(feature(b"kern", 0)),
        FontKerning::Normal => features.push(feature(b"kern", 1)),
        FontKerning::Auto if request.rendering == TextRendering::OptimizeSpeed => {
            features.push(feature(b"kern", 0));
        }
        FontKerning::Auto => {}
    }
    if request.rendering == TextRendering::OptimizeSpeed {
        features.push(feature(b"liga", 0));
        features.push(feature(b"clig", 0));
    }
    if native_caps {
        features.extend(caps_feature_tags(request.caps).iter().map(|tag| feature(tag, 1)));
    }
    features
}

fn text_style(
    request: &TextRequest<'_>,
    size: f32,
    features: &[FontFeature],
) -> TextStyle<'static, 'static, ()> {
    let font = request.font;
    let font_style = match font.slant {
        FontSlant::Normal => FontStyle::Normal,
        FontSlant::Italic => FontStyle::Italic,
        FontSlant::Oblique(degrees) => FontStyle::Oblique(Some(degrees)),
    };
    let stretch = if request.stretch == FontStretch::Normal {
        font.stretch_percent
    } else {
        request.stretch.percent()
    };
    TextStyle {
        font_family: FontFamily::Source(std::borrow::Cow::Owned(font.family.clone())),
        font_size: size,
        font_width: FontWidth::from_percentage(stretch),
        font_style,
        font_weight: FontWeight::new(font.weight),
        font_features: FontFeatures::List(std::borrow::Cow::Owned(features.to_vec())),
        letter_spacing: request.letter_spacing,
        word_spacing: request.word_spacing,
        ..TextStyle::default()
    }
}

fn has_gsub_feature(font: &FontRef<'_>, tag: &[u8; 4]) -> bool {
    let tag = skrifa::Tag::new(tag);
    font.gsub()
        .ok()
        .and_then(|gsub| gsub.feature_list().ok())
        .is_some_and(|list| {
            list.feature_records()
                .iter()
                .any(|record| record.feature_tag() == tag)
        })
}

/// Text with synthesized small capitals: each char maps to a run that is either normal size
/// or `SMALL_CAPS_SCALE`.
fn synthesize_caps(text: &str, caps: FontVariantCaps) -> (String, Vec<(std::ops::Range<usize>, bool)>) {
    let mut out = String::with_capacity(text.len());
    let mut runs: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
    for ch in text.chars() {
        let (small, mapped): (bool, Vec<char>) = match caps {
            FontVariantCaps::SmallCaps | FontVariantCaps::PetiteCaps if ch.is_lowercase() => {
                (true, ch.to_uppercase().collect())
            }
            FontVariantCaps::AllSmallCaps | FontVariantCaps::AllPetiteCaps
                if ch.is_lowercase() =>
            {
                (true, ch.to_uppercase().collect())
            }
            FontVariantCaps::AllSmallCaps | FontVariantCaps::AllPetiteCaps
                if ch.is_uppercase() =>
            {
                (true, vec![ch])
            }
            FontVariantCaps::Unicase if ch.is_uppercase() => (true, vec![ch]),
            _ => (false, vec![ch]),
        };
        let start = out.len();
        out.extend(mapped);
        let end = out.len();
        match runs.last_mut() {
            Some((range, last_small)) if *last_small == small => range.end = end,
            _ => runs.push((start..end, small)),
        }
    }
    (out, runs)
}

/// Font-level baselines in px (positive distances from the alphabetic baseline).
#[derive(Clone, Copy, Debug, Default)]
struct FontBaselines {
    /// Rounded font ascent and descent.
    ascent: f32,
    descent: f32,
    /// Em box normalized from the typographic ascender/descender.
    em_ascent: f32,
    em_descent: f32,
    hanging: f32,
    ideographic: f32,
}

fn layout_unit_round(v: f32) -> f32 {
    (v * 64.0).round() / 64.0
}

fn font_baselines(font: &FontRef<'_>, size: f32, location: LocationRef<'_>) -> FontBaselines {
    let metrics = Metrics::new(font, Size::new(size), location);
    let ascent = metrics.ascent.round();
    let descent = (-metrics.descent).round();
    // Typographic metrics normalized so that ascent + descent equals the font size.
    let upem = f32::from(metrics.units_per_em.max(1));
    let (typo_ascent, typo_descent) = font
        .os2()
        .ok()
        .map(|os2| {
            (
                f32::from(os2.s_typo_ascender()) * size / upem,
                -f32::from(os2.s_typo_descender()) * size / upem,
            )
        })
        .filter(|(a, d)| *a >= 0.0 && *d >= 0.0 && a + d > 0.0)
        .unwrap_or((ascent, descent));
    let (em_ascent, em_descent) = if typo_ascent + typo_descent > 0.0 {
        let normalized = layout_unit_round(typo_ascent * size / (typo_ascent + typo_descent));
        (normalized, layout_unit_round(size) - normalized)
    } else {
        (0.0, 0.0)
    };
    FontBaselines {
        ascent,
        descent,
        em_ascent,
        em_descent,
        hanging: ascent * 0.8,
        ideographic: descent,
    }
}

/// One glyph after shaping, before anchoring.
struct ShapedGlyph {
    run: usize,
    id: u32,
    /// Pen position relative to the start of the text, alphabetic baseline at y = 0.
    x: f64,
    y: f64,
}

struct ShapedRun {
    data: parley::FontData,
    coords: Vec<NormalizedCoord>,
    size: f32,
    shear: f32,
    embolden: bool,
}

/// Uniform device scale when the transform is `s * identity + translation` with `s > 0`.
fn uniform_scale(ctm: [f64; 6]) -> Option<f64> {
    let [a, b, c, d, ..] = ctm;
    (b == 0.0 && c == 0.0 && a == d && a > 0.0 && a.is_finite()).then_some(a)
}

/// Shapes `request.text` and returns outlines positioned for fillText/strokeText together with
/// the matching metrics. Returns an empty outline for empty text or when no font resolves.
pub fn layout_text(request: &TextRequest<'_>) -> TextOutline {
    let text = prepare_text(request.text);
    let mut outline = TextOutline {
        width_scale: 1.0,
        ..TextOutline::default()
    };
    let size = request.font.size_px;
    if !size.is_finite() || size <= 0.0 {
        return outline;
    }
    let subpixel = request.rendering == TextRendering::GeometricPrecision;
    let rtl = request.direction == TextDirection::Rtl;

    let mut glyphs: Vec<ShapedGlyph> = Vec::new();
    let mut runs: Vec<ShapedRun> = Vec::new();
    let mut baselines = FontBaselines {
        ascent: (size * 0.8).round(),
        descent: (size * 0.2).round(),
        em_ascent: size * 0.8,
        em_descent: size * 0.2,
        hanging: (size * 0.8).round() * 0.8,
        ideographic: (size * 0.2).round(),
    };
    let mut width = 0.0_f64;

    with_shaping(|shaping| {
        let Shaping { fonts, layouts } = shaping;
        if text.is_empty() {
            return;
        }
        // First pass with native caps features; synthesize when the font lacks them.
        let wants_caps = !matches!(
            request.caps,
            FontVariantCaps::Normal | FontVariantCaps::TitlingCaps
        );
        let mut synthesized: Option<(String, Vec<(std::ops::Range<usize>, bool)>)> = None;
        if wants_caps {
            let features = font_features(request, true);
            let mut builder = layouts.style_run_builder(fonts, &text, 1.0, false);
            builder.set_base_direction(if rtl { BaseDirection::Rtl } else { BaseDirection::Ltr });
            let style = builder.push_style(text_style(request, size, &features));
            builder.push_style_run(style, ..);
            let mut layout = builder.build(&text);
            layout.break_all_lines(None);
            let supported = layout
                .lines()
                .flat_map(|line| line.items().collect::<Vec<_>>())
                .find_map(|item| match item {
                    PositionedLayoutItem::GlyphRun(run) => {
                        let font = run.run().font();
                        let data: &[u8] = font.font.data.as_ref();
                        FontRef::from_index(data, font.font.index).ok().map(|font| {
                            caps_feature_tags(request.caps)
                                .iter()
                                .all(|tag| has_gsub_feature(&font, tag))
                        })
                    }
                    PositionedLayoutItem::InlineBox(_) => None,
                })
                .unwrap_or(true);
            if !supported {
                synthesized = Some(synthesize_caps(&text, request.caps));
            }
        }
        let features = font_features(request, wants_caps && synthesized.is_none());
        let (shaped_text, style_runs) = match &synthesized {
            Some((text, runs)) => (text.as_str(), runs.clone()),
            None => (text.as_str(), vec![(0..text.len(), false)]),
        };
        let mut builder = layouts.style_run_builder(fonts, shaped_text, 1.0, false);
        builder.set_base_direction(if rtl { BaseDirection::Rtl } else { BaseDirection::Ltr });
        let normal = builder.push_style(text_style(request, size, &features));
        let small = builder.push_style(text_style(request, size * SMALL_CAPS_SCALE, &features));
        for (range, is_small) in style_runs {
            builder.push_style_run(if is_small { small } else { normal }, range);
        }
        let mut layout = builder.build(shaped_text);
        layout.break_all_lines(None);

        let mut first_run = true;
        let mut pen = 0.0_f64;
        let mut line_baseline = None;
        for line in layout.lines() {
            // Canvas text is single line; newlines were turned into spaces above.
            let baseline = *line_baseline.get_or_insert(line.metrics().baseline);
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                    continue;
                };
                let run = glyph_run.run();
                let instance = run.font();
                let data: &[u8] = instance.font.data.as_ref();
                let Ok(font_ref) = FontRef::from_index(data, instance.font.index) else {
                    continue;
                };
                let coords: Vec<NormalizedCoord> = run
                    .normalized_coords()
                    .iter()
                    .map(|c| NormalizedCoord::from_bits(c.to_bits()))
                    .collect();
                let location = LocationRef::new(&coords);
                if first_run {
                    baselines = font_baselines(&font_ref, size, location);
                    first_run = false;
                }
                let run_size = run.font_size();
                let glyph_metrics = GlyphMetrics::new(&font_ref, Size::new(run_size), location);
                let run_index = runs.len();
                runs.push(ShapedRun {
                    data: instance.font.clone(),
                    coords: coords.clone(),
                    size: run_size,
                    shear: if instance.synthesis.skew().is_some() {
                        SYNTHETIC_ITALIC_SHEAR
                    } else {
                        0.0
                    },
                    embolden: instance.synthesis.embolden(),
                });
                if glyphs.is_empty() {
                    pen = f64::from(glyph_run.offset());
                }
                for glyph in glyph_run.glyphs() {
                    let shaped_advance = f64::from(glyph.advance);
                    let advance = if subpixel {
                        shaped_advance
                    } else {
                        // Whole-pixel font advance; kerning and spacing deltas stay fractional.
                        let default = glyph_metrics
                            .advance_width(GlyphId::new(glyph.id))
                            .map_or(shaped_advance, f64::from);
                        default.round() + (shaped_advance - default)
                    };
                    glyphs.push(ShapedGlyph {
                        run: run_index,
                        id: glyph.id,
                        x: pen + f64::from(glyph.x),
                        y: f64::from(glyph.y + glyph_run.baseline() - baseline),
                    });
                    pen += advance;
                }
            }
        }
        width = if subpixel { f64::from(layout.full_width()) } else { pen };
    });

    // Anchor: alignment and baseline.
    let mut squeeze = 1.0_f64;
    if let Some(max_width) = request.max_width
        && max_width.is_finite()
        && width > max_width
        && width > 0.0
    {
        squeeze = (max_width / width).max(0.0);
    }
    let shown_width = width * squeeze;
    let align_shift = match request.align {
        TextAlign::Left => 0.0,
        TextAlign::Right => -shown_width,
        TextAlign::Center => -shown_width / 2.0,
        TextAlign::Start if rtl => -shown_width,
        TextAlign::Start => 0.0,
        TextAlign::End if rtl => 0.0,
        TextAlign::End => -shown_width,
    };
    let baseline_shift = f64::from(request.baseline.offset_to_alphabetic(&baselines));

    // Glyph masks: hinted at the device size, origins on the device pixel grid.
    let device_scale = uniform_scale(request.ctm)
        .filter(|s| !subpixel && squeeze == 1.0 && size as f64 * s <= f64::from(MAX_GLYPH_MASK_SIZE));
    outline.glyph_masks = uniform_scale(request.ctm)
        .is_some_and(|s| size as f64 * s <= f64::from(MAX_GLYPH_MASK_SIZE));
    let [_, _, _, _, e, f] = request.ctm;

    let mut elements = Vec::new();
    let mut bitmaps = Vec::new();
    let mut embolden = 0.0_f32;
    for glyph in &glyphs {
        let run = &runs[glyph.run];
        if run.embolden {
            embolden = embolden.max(run.size / SYNTHETIC_BOLD_DIVISOR);
        }
        let data: &[u8] = run.data.data.as_ref();
        let Ok(font_ref) = FontRef::from_index(data, run.data.index) else {
            continue;
        };
        let location = LocationRef::new(&run.coords);
        let mut origin_x = request.x + align_shift + glyph.x * squeeze;
        let mut origin_y = request.y + baseline_shift + glyph.y;
        if let Some(s) = device_scale {
            origin_x = ((s * origin_x + e + 0.5).floor() - e) / s;
            origin_y = ((s * origin_y + f + 0.5).floor() - f) / s;
        }
        let gid = GlyphId::new(glyph.id);

        // Color bitmap glyphs (emoji fonts) take precedence over outlines.
        if let Some(bitmap) = bitmap_glyph(&font_ref, run.size, gid, origin_x, origin_y, squeeze) {
            bitmaps.push(bitmap);
            continue;
        }
        let outlines = font_ref.outline_glyphs();
        let Some(glyph_outline) = outlines.get(gid) else {
            continue;
        };
        let mut pen = PenCollector {
            elements: Vec::new(),
            origin_x,
            origin_y,
            scale: 1.0,
            squeeze,
            shear: run.shear,
        };
        let drawn = match device_scale {
            Some(s) => {
                let ppem = run.size * s as f32;
                let options = HintingOptions {
                    target: SmoothMode::Light.into(),
                    ..HintingOptions::default()
                };
                match HintingInstance::new(&outlines, Size::new(ppem), location, options) {
                    Ok(instance) => {
                        pen.scale = s;
                        glyph_outline
                            .draw(DrawSettings::hinted(&instance, false), &mut pen)
                            .is_ok()
                    }
                    Err(_) => false,
                }
            }
            None => false,
        };
        if !drawn {
            pen.scale = 1.0;
            pen.elements.clear();
            let settings = DrawSettings::unhinted(Size::new(run.size), location);
            if glyph_outline.draw(settings, &mut pen).is_err() {
                continue;
            }
        }
        elements.append(&mut pen.elements);
    }

    // Metrics relative to the anchor.
    let ink = outline_bounds(&elements).map(|(x0, y0, x1, y1)| {
        let mut bounds = (x0, y0, x1, y1);
        for bitmap in &bitmaps {
            let [x, y, w, h] = bitmap.rect;
            bounds = (
                bounds.0.min(x),
                bounds.1.min(y),
                bounds.2.max(x + w),
                bounds.3.max(y + h),
            );
        }
        bounds
    });
    let ink = ink.or_else(|| {
        bitmaps.iter().fold(None, |acc: Option<(f64, f64, f64, f64)>, bitmap| {
            let [x, y, w, h] = bitmap.rect;
            Some(match acc {
                None => (x, y, x + w, y + h),
                Some(b) => (b.0.min(x), b.1.min(y), b.2.max(x + w), b.3.max(y + h)),
            })
        })
    });
    let ascent = f64::from(baselines.ascent);
    let descent = f64::from(baselines.descent);
    let offset = baseline_shift;
    outline.metrics = TextMetrics {
        width: shown_width,
        actual_bounding_box_left: 0.0,
        actual_bounding_box_right: 0.0,
        font_bounding_box_ascent: ascent - offset,
        font_bounding_box_descent: descent + offset,
        actual_bounding_box_ascent: 0.0,
        actual_bounding_box_descent: 0.0,
        em_height_ascent: f64::from(baselines.em_ascent) - offset,
        em_height_descent: f64::from(baselines.em_descent) + offset,
        hanging_baseline: f64::from(baselines.hanging) - offset,
        alphabetic_baseline: -offset,
        ideographic_baseline: -f64::from(baselines.ideographic) - offset,
    };
    if let Some((min_x, min_y, max_x, max_y)) = ink {
        outline.metrics.actual_bounding_box_left = request.x - min_x;
        outline.metrics.actual_bounding_box_right = max_x - request.x;
        outline.metrics.actual_bounding_box_ascent = request.y - min_y;
        outline.metrics.actual_bounding_box_descent = max_y - request.y;
    }
    outline.elements = elements;
    outline.bitmaps = bitmaps;
    outline.width_scale = squeeze;
    outline.embolden = embolden;
    outline
}

/// An embedded color bitmap for `gid` at `size`, placed at the glyph origin.
fn bitmap_glyph(
    font: &FontRef<'_>,
    size: f32,
    gid: GlyphId,
    origin_x: f64,
    origin_y: f64,
    squeeze: f64,
) -> Option<GlyphBitmap> {
    let strikes = BitmapStrikes::new(font);
    if strikes.is_empty() {
        return None;
    }
    let glyph = strikes.glyph_for_size(Size::new(size), gid)?;
    let (rgba, width, height) = match glyph.data {
        BitmapData::Png(bytes) => {
            let image = aries_image::decode_raster_image(bytes).ok()?.image;
            (image.rgba, image.width, image.height)
        }
        BitmapData::Bgra(bytes) => {
            let mut rgba = Vec::with_capacity(bytes.len());
            for px in bytes.chunks_exact(4) {
                let [b, g, r, a] = [px[0], px[1], px[2], px[3]];
                rgba.extend_from_slice(&crate::premul::unpremultiply_pixel([r, g, b, a]));
            }
            (rgba, glyph.width, glyph.height)
        }
        BitmapData::Mask(_) => return None,
    };
    if width == 0 || height == 0 {
        return None;
    }
    let scale = f64::from(size) / f64::from(glyph.ppem_y.max(1.0));
    let w = f64::from(width) * scale * squeeze;
    let h = f64::from(height) * scale;
    let x = origin_x + f64::from(glyph.inner_bearing_x) * scale * squeeze;
    let y = match glyph.placement_origin {
        Origin::TopLeft => origin_y - f64::from(glyph.inner_bearing_y) * scale,
        Origin::BottomLeft => origin_y - f64::from(glyph.inner_bearing_y) * scale - h,
    };
    Some(GlyphBitmap {
        rgba: Arc::new(rgba),
        width,
        height,
        rect: [x, y, w, h],
    })
}

/// Exact extents of the outline, sampling curves densely enough for sub-pixel accuracy.
fn outline_bounds(elements: &[OutlineElement]) -> Option<(f64, f64, f64, f64)> {
    let mut bounds: Option<(f64, f64, f64, f64)> = None;
    let mut include = |x: f64, y: f64| {
        bounds = Some(match bounds {
            None => (x, y, x, y),
            Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
        });
    };
    let mut current = [0.0_f64; 2];
    let mut start = [0.0_f64; 2];
    let p = |v: [f32; 2]| [f64::from(v[0]), f64::from(v[1])];
    for element in elements {
        match *element {
            OutlineElement::MoveTo(v) => {
                current = p(v);
                start = current;
                include(current[0], current[1]);
            }
            OutlineElement::LineTo(v) => {
                current = p(v);
                include(current[0], current[1]);
            }
            OutlineElement::QuadTo(c, v) => {
                let (c, v) = (p(c), p(v));
                for step in 1..=16 {
                    let t = f64::from(step) / 16.0;
                    let u = 1.0 - t;
                    include(
                        u * u * current[0] + 2.0 * u * t * c[0] + t * t * v[0],
                        u * u * current[1] + 2.0 * u * t * c[1] + t * t * v[1],
                    );
                }
                current = v;
            }
            OutlineElement::CubicTo(a, b, v) => {
                let (a, b, v) = (p(a), p(b), p(v));
                for step in 1..=24 {
                    let t = f64::from(step) / 24.0;
                    let u = 1.0 - t;
                    include(
                        u * u * u * current[0]
                            + 3.0 * u * u * t * a[0]
                            + 3.0 * u * t * t * b[0]
                            + t * t * t * v[0],
                        u * u * u * current[1]
                            + 3.0 * u * u * t * a[1]
                            + 3.0 * u * t * t * b[1]
                            + t * t * t * v[1],
                    );
                }
                current = v;
            }
            OutlineElement::Close => current = start,
        }
    }
    bounds
}

/// Measures with the default alignment and baseline. Kept for callers that only need a width.
pub fn measure_text_width(text: &str, font: &str) -> f64 {
    let parsed = ParsedFont::parse(font).unwrap_or_default();
    layout_text(&TextRequest::new(text, &parsed)).metrics.width
}

/// Returns `(ascent, descent)` of the ink above/below the chosen baseline.
pub fn measure_text_vertical_bounds(text: &str, font: &str, baseline: TextBaseline) -> (f64, f64) {
    let parsed = ParsedFont::parse(font).unwrap_or_default();
    let mut request = TextRequest::new(text, &parsed);
    request.baseline = baseline;
    let metrics = layout_text(&request).metrics;
    (
        metrics.actual_bounding_box_ascent,
        metrics.actual_bounding_box_descent,
    )
}

/// Full metrics for `measureText` (identity transform, as the reference engine measures).
pub fn measure_text(request: &TextRequest<'_>) -> TextMetrics {
    let mut request = *request;
    request.ctm = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    layout_text(&request).metrics
}

/// Parses `font`, falling back to the canvas default when it is invalid.
pub fn parse_font_or_default(font: &str) -> Arc<ParsedFont> {
    Arc::new(ParsedFont::parse(font).unwrap_or_else(|| {
        ParsedFont::parse(DEFAULT_FONT).expect("the default canvas font is valid")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_enums_round_trip() {
        for value in ["top", "hanging", "middle", "alphabetic", "ideographic", "bottom"] {
            assert_eq!(TextBaseline::parse(value).unwrap().as_str(), value);
        }
        assert_eq!(TextRendering::parse("geometricPrecision"), Some(TextRendering::GeometricPrecision));
        assert_eq!(FontVariantCaps::parse("all-small-caps"), Some(FontVariantCaps::AllSmallCaps));
        assert_eq!(FontStretch::from_percent(75.0), FontStretch::Condensed);
        assert!(FontKerning::parse("bogus").is_none());
    }

    #[test]
    fn measure_scales_with_font_size() {
        let small = measure_text_width("Hi", "10px sans-serif");
        let large = measure_text_width("Hi", "24px sans-serif");
        // Machines without any font report zero for both; with a font the larger one is wider.
        assert!(large >= small);
    }

    #[test]
    fn empty_text_has_zero_width_and_no_outline() {
        let font = ParsedFont::default();
        let outline = layout_text(&TextRequest::new("", &font));
        assert!(outline.elements.is_empty());
        assert_eq!(outline.metrics.width, 0.0);
    }

    #[test]
    fn synthesized_small_caps_uppercases_lowercase_letters() {
        let (text, runs) = synthesize_caps("Ab", FontVariantCaps::SmallCaps);
        assert_eq!(text, "AB");
        assert_eq!(runs, vec![(0..1, false), (1..2, true)]);
    }
}
