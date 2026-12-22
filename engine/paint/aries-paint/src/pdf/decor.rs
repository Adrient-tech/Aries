//! What a printed document adds around the page content: the header and
//! footer text in the page margins, and the outline (bookmarks) built from the
//! document's headings.

use krilla::{
    destination::XyzDestination,
    geom::Point as PdfPoint,
    outline::{Outline, OutlineNode},
    surface::Surface,
    text::{Font, GlyphId, KrillaGlyph},
};
use aries_layout::{PaintColor, PaintFragment, PaintSnapshot};
use peniko::kurbo::{Affine, Point};
use skrifa::MetadataProvider;

use super::{PdfOptions, PdfPages, primitives};

/// Page furniture requested by the print dialog, with the document facts it
/// prints. Empty fields print nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PdfDecor {
    /// Draw the title, date, address and page number in the margins.
    pub header_footer: bool,
    pub title: String,
    pub url: String,
    pub date: String,
    /// Headings in document order as `(level 1..=6, text)`. Each one that is
    /// found in the printed text becomes a bookmark. Empty: no outline.
    pub headings: Vec<(u8, String)>,
}

/// Margin that must be free above and below the content for the header and
/// footer text, in points. Pages with smaller margins print without it.
pub const HEADER_FOOTER_MIN_MARGIN: f64 = 24.0;

const MARGIN_TEXT_SIZE: f32 = 8.0;
const MARGIN_TEXT_COLOR: PaintColor = PaintColor {
    red: 0.25,
    green: 0.25,
    blue: 0.25,
    alpha: 1.0,
};

/// A font from the document that can draw the margin text.
pub(super) struct MarginFont {
    font: Font,
    resource: usize,
}

impl MarginFont {
    /// The first font of the snapshot that has a glyph for most of `sample`.
    pub(super) fn pick(snapshot: &PaintSnapshot, sample: &str) -> Option<Self> {
        let wanted: Vec<char> = sample.chars().filter(|ch| !ch.is_whitespace()).collect();
        let mut best: Option<(usize, usize)> = None;
        for (resource, entry) in snapshot.fonts.iter().enumerate() {
            let Ok(face) = skrifa::FontRef::from_index(entry.font.data.as_ref(), entry.font.index)
            else {
                continue;
            };
            let charmap = face.charmap();
            let covered = wanted
                .iter()
                .filter(|ch| charmap.map(**ch).is_some())
                .count();
            // Fonts without the digits are icon or symbol fonts.
            let digits = "0123456789"
                .chars()
                .filter(|ch| charmap.map(*ch).is_some())
                .count();
            if digits < 10 {
                continue;
            }
            if best.is_none_or(|(_, count)| covered > count) {
                best = Some((resource, covered));
            }
            if covered == wanted.len() {
                break;
            }
        }
        let (resource, _) = best?;
        let data = &snapshot.fonts[resource].font;
        let (bytes, _) = data.data.clone().into_raw_parts();
        let font = Font::new(bytes.into(), data.index)?;
        Some(Self { font, resource })
    }

    fn glyphs(&self, snapshot: &PaintSnapshot, text: &str) -> (Vec<KrillaGlyph>, f32) {
        let data = &snapshot.fonts[self.resource].font;
        let Ok(face) = skrifa::FontRef::from_index(data.data.as_ref(), data.index) else {
            return (Vec::new(), 0.0);
        };
        let charmap = face.charmap();
        let metrics = face.glyph_metrics(
            skrifa::instance::Size::new(MARGIN_TEXT_SIZE),
            &[] as &[skrifa::instance::NormalizedCoord],
        );
        let mut glyphs = Vec::new();
        let mut width = 0.0;
        for (offset, ch) in text.char_indices() {
            let Some(id) = charmap.map(ch) else {
                continue;
            };
            let advance = metrics.advance_width(id).unwrap_or(MARGIN_TEXT_SIZE * 0.5);
            width += advance;
            glyphs.push(KrillaGlyph {
                glyph_id: GlyphId::new(id.to_u32()),
                text_range: offset..offset + ch.len_utf8(),
                x_advance: advance / MARGIN_TEXT_SIZE,
                y_advance: 0.0,
                x_offset: 0.0,
                y_offset: 0.0,
                location: None,
            });
        }
        (glyphs, width)
    }

    /// Draws `text` with its baseline at `y`. `right` aligns the end of the
    /// text to `x`; the text is shortened with an ellipsis to fit `max_width`.
    fn draw(
        &self,
        surface: &mut Surface<'_>,
        snapshot: &PaintSnapshot,
        text: &str,
        x: f64,
        y: f64,
        right: bool,
        max_width: f64,
    ) {
        if text.is_empty() || max_width <= 0.0 {
            return;
        }
        let mut shown = text.to_owned();
        let mut chars = shown.chars().count();
        let (mut glyphs, mut width) = self.glyphs(snapshot, &shown);
        while f64::from(width) > max_width && chars > 1 {
            chars -= 1;
            shown = text.chars().take(chars).collect::<String>() + "\u{2026}";
            (glyphs, width) = self.glyphs(snapshot, &shown);
        }
        if glyphs.is_empty() || f64::from(width) > max_width {
            return;
        }
        let start = if right { x - f64::from(width) } else { x };
        surface.set_fill(Some(primitives::fill(MARGIN_TEXT_COLOR)));
        surface.set_stroke(None);
        surface.draw_glyphs(
            PdfPoint::from_xy(start as f32, y as f32),
            &glyphs,
            self.font.clone(),
            &shown,
            MARGIN_TEXT_SIZE,
            false,
        );
    }
}

/// Draws the header (title left, date right) and the footer (address left,
/// page number right) of one output page.
pub(super) fn draw_header_footer(
    surface: &mut Surface<'_>,
    snapshot: &PaintSnapshot,
    font: &MarginFont,
    decor: &PdfDecor,
    options: &PdfOptions,
    page_number: usize,
    page_count: usize,
) {
    if options.margin_top < HEADER_FOOTER_MIN_MARGIN
        || options.margin_bottom < HEADER_FOOTER_MIN_MARGIN
    {
        return;
    }
    let left = options.margin_left;
    let right = options.width - options.margin_right;
    let span = right - left;
    let header_y = options.margin_top * 0.5 + f64::from(MARGIN_TEXT_SIZE) * 0.35;
    let footer_y = options.height - options.margin_bottom * 0.5 + f64::from(MARGIN_TEXT_SIZE) * 0.35;
    font.draw(surface, snapshot, &decor.title, left, header_y, false, span * 0.68);
    font.draw(surface, snapshot, &decor.date, right, header_y, true, span * 0.28);
    font.draw(surface, snapshot, &decor.url, left, footer_y, false, span * 0.8);
    let number = format!("{page_number}/{page_count}");
    font.draw(surface, snapshot, &number, right, footer_y, true, span * 0.16);
}

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Finds each heading in the printed text, in order, and returns where it
/// starts as `(level, title, document y in snapshot pixels, x)`.
fn locate_headings(snapshot: &PaintSnapshot, headings: &[(u8, String)]) -> Vec<(u8, String, f64, f64)> {
    let mut found = Vec::new();
    let mut next = 0;
    // Text of the heading being matched so far, from runs in paint order.
    let mut matched = String::new();
    let mut start: Option<(f64, f64)> = None;
    for fragment in &snapshot.fragments {
        let PaintFragment::GlyphRun(run) = fragment else {
            continue;
        };
        let Some(semantics) = &run.text else {
            continue;
        };
        let Some(first) = run.glyphs.first() else {
            continue;
        };
        let Some((level, title)) = headings.get(next) else {
            break;
        };
        let title = normalized(title);
        if title.is_empty() {
            next += 1;
            continue;
        }
        // Only the text this run draws.
        let mut piece = String::new();
        let mut covered = 0;
        for range in &semantics.clusters {
            if range.start < covered {
                continue;
            }
            covered = range.end;
            if let Some(part) = semantics.text.get(range.clone()) {
                piece.push_str(part);
            }
        }
        let piece = normalized(&piece);
        if piece.is_empty() {
            continue;
        }
        let candidate = if matched.is_empty() {
            piece.clone()
        } else {
            format!("{matched} {piece}")
        };
        if title.starts_with(&candidate) {
            if matched.is_empty() {
                let at = Affine::new(run.transform.coefficients)
                    * Point::new(f64::from(first.x), f64::from(first.y - run.font_size));
                start = Some((at.y, at.x));
            }
            matched = candidate;
            if matched.len() >= title.len() {
                if let Some((y, x)) = start.take() {
                    found.push((*level, title.clone(), y.max(0.0), x.max(0.0)));
                }
                matched.clear();
                next += 1;
            }
        } else if !matched.is_empty() {
            // A different text interrupted the heading; start over.
            matched.clear();
            start = None;
            if title.starts_with(&piece) {
                let at = Affine::new(run.transform.coefficients)
                    * Point::new(f64::from(first.x), f64::from(first.y - run.font_size));
                start = Some((at.y, at.x));
                matched = piece;
                if matched.len() >= title.len()
                    && let Some((y, x)) = start.take()
                {
                    found.push((*level, title.clone(), y.max(0.0), x.max(0.0)));
                    matched.clear();
                    next += 1;
                }
            }
        }
    }
    found
}

/// The bookmarks of the document: one entry per heading found in the printed
/// text, nested by heading level, pointing at the output page that holds it.
pub(super) fn outline(
    snapshot: &PaintSnapshot,
    decor: &PdfDecor,
    pages: &PdfPages,
    selected: &std::collections::BTreeMap<usize, usize>,
    scale: f64,
    options: &PdfOptions,
) -> Option<Outline> {
    if decor.headings.is_empty() {
        return None;
    }
    let located = locate_headings(snapshot, &decor.headings);
    // Flat entries first: (level, node), then folded by level.
    let mut entries: Vec<(u8, OutlineNode)> = Vec::new();
    for (level, title, y, x) in located {
        let original = pages.at(y);
        let Some(&output) = selected.get(&original) else {
            continue;
        };
        let shift = pages
            .repeated_header(original)
            .map_or(0.0, |header| (header.end - header.start) * scale);
        let point = PdfPoint::from_xy(
            (options.margin_left + x * scale) as f32,
            (options.margin_top + shift + (y - pages.band(original).start) * scale).max(0.0) as f32,
        );
        entries.push((level, OutlineNode::new(title, XyzDestination::new(output, point))));
    }
    if entries.is_empty() {
        return None;
    }
    let mut outline = Outline::new();
    // Stack of open parents: (level, node). A heading closes every open
    // parent of the same or a deeper level.
    let mut stack: Vec<(u8, OutlineNode)> = Vec::new();
    fn close_to(stack: &mut Vec<(u8, OutlineNode)>, outline: &mut Outline, level: u8) {
        while stack.last().is_some_and(|(open, _)| *open >= level) {
            let (_, node) = stack.pop().expect("stack is not empty");
            match stack.last_mut() {
                Some((_, parent)) => parent.push_child(node),
                None => outline.push_child(node),
            }
        }
    }
    for (level, node) in entries {
        close_to(&mut stack, &mut outline, level);
        stack.push((level, node));
    }
    close_to(&mut stack, &mut outline, 0);
    Some(outline)
}
