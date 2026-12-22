//! `@font-face` `size-adjust`, `ascent-override`, `descent-override` and
//! `line-gap-override`.
//!
//! The values are written into the font's own tables when a web font is
//! registered, so shaping, line boxes and baselines all see them without any
//! per-run special case, and a fallback font swapped for this face (same
//! family with overrides chosen to match the fallback) moves nothing.
//!
//! * `size-adjust`: `head.unitsPerEm` becomes `unitsPerEm / size-adjust`.
//!   Outlines, advances, kerning and every metric are in font units, so the
//!   whole face scales by that one factor. Only TrueType outlines (`glyf`)
//!   are scaled this way; a CFF font keeps its own font matrix, so for it the
//!   size adjustment is left out and only the overrides apply.
//! * Overrides are percentages of the used font size, which is `unitsPerEm`
//!   original font units. They replace `hhea` ascender, descender and line
//!   gap and the matching `OS/2` typographic and Windows values, so the line
//!   box is the same whichever table is read.

use std::sync::Arc;

use parley::fontique::Blob;
use read_fonts::{FontRef, TableProvider, types::Tag};

use super::font_source::sfnt_checksum;

/// The four descriptors as ratios (1.0 = 100%). `None` keeps the font's value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct FontMetricAdjust {
    size_adjust: Option<f32>,
    ascent: Option<f32>,
    descent: Option<f32>,
    line_gap: Option<f32>,
}

impl FontMetricAdjust {
    pub(super) fn parse(size_adjust: &str, ascent: &str, descent: &str, line_gap: &str) -> Self {
        // `size-adjust` must be above 0%; the overrides accept 0% and up.
        Self {
            size_adjust: percentage(size_adjust)
                .filter(|ratio| *ratio > 0.0 && (*ratio - 1.0).abs() > 1e-4),
            ascent: percentage(ascent),
            descent: percentage(descent),
            line_gap: percentage(line_gap),
        }
    }

    fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

fn percentage(text: &str) -> Option<f32> {
    let value = text.trim().strip_suffix('%')?.trim().parse::<f32>().ok()?;
    (value.is_finite() && (0.0..=100_000.0).contains(&value)).then_some(value / 100.0)
}

/// The font with the adjustments written in, or `None` when nothing applies
/// or the data cannot be rewritten (the original font is used unchanged).
pub(super) fn apply_metric_adjust(bytes: &Blob<u8>, adjust: &FontMetricAdjust) -> Option<Blob<u8>> {
    if adjust.is_neutral() {
        return None;
    }
    let font = FontRef::new(bytes.as_ref()).ok()?;
    let head = font.table_data(Tag::new(b"head"))?;
    let head = head.as_bytes();
    if head.len() < 20 {
        return None;
    }
    let upem = f32::from(u16::from_be_bytes([head[18], head[19]]));
    if upem < 16.0 {
        return None;
    }
    let is_truetype = font.table_data(Tag::new(b"glyf")).is_some();
    let new_upem = match adjust.size_adjust {
        Some(ratio) if is_truetype => Some((upem / ratio).round().clamp(16.0, 16384.0) as u16),
        _ => None,
    };
    if new_upem.is_none()
        && adjust.ascent.is_none()
        && adjust.descent.is_none()
        && adjust.line_gap.is_none()
    {
        return None;
    }
    let units = |ratio: f32| (ratio * upem).round().clamp(0.0, 32767.0) as i16;
    let patch = |tag: Tag, data: &[u8]| -> Option<Vec<u8>> {
        let mut out = data.to_vec();
        if tag == Tag::new(b"head") {
            let value = new_upem?;
            out[18..20].copy_from_slice(&value.to_be_bytes());
            return Some(out);
        }
        if tag == Tag::new(b"hhea") && out.len() >= 10 {
            if let Some(ratio) = adjust.ascent {
                out[4..6].copy_from_slice(&units(ratio).to_be_bytes());
            }
            if let Some(ratio) = adjust.descent {
                out[6..8].copy_from_slice(&(-units(ratio)).to_be_bytes());
            }
            if let Some(ratio) = adjust.line_gap {
                out[8..10].copy_from_slice(&units(ratio).to_be_bytes());
            }
            return Some(out);
        }
        if tag == Tag::new(b"OS/2") && out.len() >= 78 {
            if let Some(ratio) = adjust.ascent {
                out[68..70].copy_from_slice(&units(ratio).to_be_bytes());
                out[74..76].copy_from_slice(&(units(ratio) as u16).to_be_bytes());
            }
            if let Some(ratio) = adjust.descent {
                out[70..72].copy_from_slice(&(-units(ratio)).to_be_bytes());
                out[76..78].copy_from_slice(&(units(ratio) as u16).to_be_bytes());
            }
            if let Some(ratio) = adjust.line_gap {
                out[72..74].copy_from_slice(&units(ratio).to_be_bytes());
            }
            return Some(out);
        }
        None
    };
    rebuild_sfnt(&font, &patch)
}

/// Writes `font` as one standalone SFNT. `patch` may replace the bytes of a
/// table; the directory is written from the patched length. The signature
/// table is dropped (it would no longer match).
pub(super) fn rebuild_sfnt(
    font: &FontRef<'_>,
    patch: &dyn Fn(Tag, &[u8]) -> Option<Vec<u8>>,
) -> Option<Blob<u8>> {
    let directory = font.table_directory();
    let mut records = directory.table_records().to_vec();
    records.retain(|record| record.tag() != Tag::new(b"DSIG"));
    records.sort_by_key(|record| record.tag());
    let count = u16::try_from(records.len()).ok()?;
    if count == 0 || count > 4095 {
        return None;
    }
    let selector = count.ilog2() as u16;
    let search_range = (1_u16 << selector) * 16;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&directory.sfnt_version().to_be_bytes());
    for value in [count, search_range, selector, count * 16 - search_range] {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    bytes.resize(12 + records.len() * 16, 0);
    let mut head_offset = None;
    for (index, record) in records.iter().enumerate() {
        let data = font.table_data(record.tag())?;
        let original = data.as_bytes();
        let patched = patch(record.tag(), original);
        let data = patched.as_deref().unwrap_or(original);
        let offset = bytes.len();
        bytes.extend_from_slice(data);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        if record.tag() == Tag::new(b"head") {
            if data.len() < 12 {
                return None;
            }
            bytes[offset + 8..offset + 12].fill(0);
            head_offset = Some(offset);
        }
        let checksum = sfnt_checksum(&bytes[offset..]);
        let entry = 12 + index * 16;
        bytes[entry..entry + 4].copy_from_slice(&record.tag().to_be_bytes());
        bytes[entry + 4..entry + 8].copy_from_slice(&checksum.to_be_bytes());
        bytes[entry + 8..entry + 12].copy_from_slice(&u32::try_from(offset).ok()?.to_be_bytes());
        bytes[entry + 12..entry + 16]
            .copy_from_slice(&u32::try_from(data.len()).ok()?.to_be_bytes());
    }
    let head = head_offset?;
    let adjustment = 0xb1b0_afba_u32.wrapping_sub(sfnt_checksum(&bytes));
    bytes[head + 8..head + 12].copy_from_slice(&adjustment.to_be_bytes());
    Some(Blob::new(Arc::new(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT: &[u8] = include_bytes!("../../tests/fixtures/aries-ahem.ttf");

    #[test]
    fn descriptors_parse_percentages_and_ignore_normal() {
        let adjust = FontMetricAdjust::parse("90%", "normal", "20%", "");
        assert_eq!(adjust.size_adjust, Some(0.9));
        assert_eq!(adjust.ascent, None);
        assert_eq!(adjust.descent, Some(0.2));
        assert!(FontMetricAdjust::parse("100%", "", "", "").is_neutral());
        assert!(FontMetricAdjust::parse("0%", "", "", "").is_neutral());
    }

    #[test]
    fn size_adjust_and_overrides_are_written_into_the_tables() {
        let blob = Blob::new(Arc::new(FONT.to_vec()));
        let adjust = FontMetricAdjust::parse("50%", "80%", "20%", "0%");
        let adjusted = apply_metric_adjust(&blob, &adjust).expect("adjusted");
        let original = FontRef::new(FONT).unwrap();
        let font = FontRef::new(adjusted.as_ref()).unwrap();
        let upem = original.head().unwrap().units_per_em();
        if original.table_data(Tag::new(b"glyf")).is_some() {
            assert_eq!(font.head().unwrap().units_per_em(), upem * 2);
        }
        let hhea = font.hhea().unwrap();
        assert_eq!(i32::from(hhea.ascender().to_i16()), (f32::from(upem) * 0.8).round() as i32);
        assert_eq!(i32::from(hhea.descender().to_i16()), -((f32::from(upem) * 0.2).round() as i32));
        assert_eq!(hhea.line_gap().to_i16(), 0);
        assert_eq!(sfnt_checksum(adjusted.as_ref()), 0xb1b0_afba);
    }
}
