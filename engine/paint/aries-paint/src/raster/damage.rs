//! Finds the screen rows a new paint snapshot changes, so the raster thread
//! repaints only those rows instead of the whole viewport. A moving or
//! fading element changes a few fragments; their old and new bounds (widened
//! for any enclosing blur or shadow filter) are the damage.

use aries_layout::{PaintFilter, PaintFragment, PaintSnapshot};
use peniko::kurbo::{Affine, Rect};

use super::filters::filter_input_bounds;
use crate::geometry::device_transform;

/// Device-pixel bounds of each fragment that differs between the fragment
/// lists (old and new places). Keeping them apart lets two small changes far
/// from each other repaint only their own rows. `None` means "unknown,
/// repaint everything".
pub(super) fn fragment_damage_rects(
    previous: &PaintSnapshot,
    current: &PaintSnapshot,
) -> Option<Vec<Rect>> {
    let (old, new) = (&previous.fragments, &current.fragments);
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    if prefix == old.len() && old.len() == new.len() {
        return Some(Vec::new());
    }
    let mut damage: Vec<Rect> = Vec::new();
    for (snapshot, fragments) in [(previous, old), (current, new)] {
        let end = fragments.len() - suffix;
        let scale = f64::from(snapshot.surface.device_scale);
        let filters = enclosing_filters(fragments, prefix, scale);
        let mut nested = filters;
        for fragment in &fragments[prefix..end] {
            match fragment {
                PaintFragment::PopLayer => {
                    nested.pop();
                    continue;
                }
                PaintFragment::PushLayer {
                    filter, transform, ..
                } => nested.push(filter.as_ref().map(|filter| {
                    (filter.clone(), device_transform(*transform, scale))
                })),
                PaintFragment::PushClip { .. } => nested.push(None),
                _ => {}
            }
            let mut bounds = fragment_bounds(snapshot, fragment, scale)?;
            // Output inside a filter layer spreads by the filter's reach.
            for (filter, transform) in nested.iter().rev().flatten() {
                bounds = filter_input_bounds(bounds, filter, *transform)
                    .union(bounds)
                    .union(filter_output_reach(bounds, filter, *transform));
            }
            if !bounds.is_finite() {
                return None;
            }
            damage.push(bounds);
        }
    }
    Some(damage)
}

/// The filter layers open at `index`, outermost first.
fn enclosing_filters(
    fragments: &[PaintFragment],
    index: usize,
    scale: f64,
) -> Vec<Option<(PaintFilter, Affine)>> {
    let mut stack = Vec::new();
    for fragment in &fragments[..index] {
        match fragment {
            PaintFragment::PushLayer {
                filter, transform, ..
            } => stack.push(
                filter
                    .as_ref()
                    .map(|filter| (filter.clone(), device_transform(*transform, scale))),
            ),
            PaintFragment::PushClip { .. } => stack.push(None),
            PaintFragment::PopLayer => {
                stack.pop();
            }
            _ => {}
        }
    }
    stack
}

/// A blur or shadow spreads output as far as it reads input.
fn filter_output_reach(bounds: Rect, filter: &PaintFilter, transform: Affine) -> Rect {
    let input = filter_input_bounds(bounds, filter, transform);
    let grow_x = (bounds.x0 - input.x0).max(input.x1 - bounds.x1).max(0.0);
    let grow_y = (bounds.y0 - input.y0).max(input.y1 - bounds.y1).max(0.0);
    bounds.inflate(grow_x, grow_y)
}

/// How far (in device pixels) any filter in the snapshot reads beyond the
/// pixels it writes. A partial repaint renders this much extra above and
/// below so blurred edges match a full repaint.
pub(super) fn filter_margin(snapshot: &PaintSnapshot) -> f64 {
    let scale = f64::from(snapshot.surface.device_scale);
    let probe = Rect::new(0.0, 0.0, 1.0, 1.0);
    snapshot
        .fragments
        .iter()
        .filter_map(|fragment| match fragment {
            PaintFragment::PushLayer {
                filter: Some(filter),
                transform,
                ..
            } => {
                let input = filter_input_bounds(probe, filter, device_transform(*transform, scale));
                Some(
                    (probe.y0 - input.y0)
                        .max(input.y1 - probe.y1)
                        .max(probe.x0 - input.x0)
                        .max(input.x1 - probe.x1),
                )
            }
            _ => None,
        })
        .fold(0.0, f64::max)
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect::new(
        f64::from(x),
        f64::from(y),
        f64::from(x + width),
        f64::from(y + height),
    )
}

/// Device bounds of what one fragment can paint. `None` = unknown.
pub(super) fn fragment_bounds(
    snapshot: &PaintSnapshot,
    fragment: &PaintFragment,
    scale: f64,
) -> Option<Rect> {
    let paint_rect = |r: aries_layout::PaintRect| rect(r.x, r.y, r.width, r.height);
    let (bounds, transform) = match fragment {
        PaintFragment::PopLayer => return Some(Rect::ZERO),
        PaintFragment::Fill {
            shape, transform, ..
        }
        | PaintFragment::PushClip { shape, transform } => (paint_rect(shape.bounds()), *transform),
        PaintFragment::PushLayer {
            clip, transform, ..
        } => (paint_rect(clip.bounds()), *transform),
        PaintFragment::Image(image) => (paint_rect(image.destination), image.transform),
        PaintFragment::SvgImage(image) => (paint_rect(image.destination), image.transform),
        PaintFragment::Border {
            rect: border,
            transform,
            ..
        } => (paint_rect(*border), *transform),
        PaintFragment::Tiles(tiles) => (
            crate::scene::tiles::grid_coverage(tiles.grid, snapshot.pixel_grid())?,
            tiles.transform,
        ),
        PaintFragment::Stroke(stroke) => {
            let grow = f64::from(stroke.width * stroke.miter_limit.max(1.0));
            (
                paint_rect(stroke.path.bounds).inflate(grow, grow),
                stroke.transform,
            )
        }
        PaintFragment::TextDecoration(line) => {
            let grow = f64::from(line.thickness) * 4.0;
            (
                rect(line.x, line.y, line.width, 0.0).inflate(grow, grow),
                line.transform,
            )
        }
        PaintFragment::GlyphRun(run) => (glyph_bounds(run), run.transform),
        PaintFragment::BoxShadow(shadow) => {
            let reach = f64::from(shadow.blur_radius * 3.0 + shadow.spread_radius.abs());
            (
                paint_rect(shadow.rect).inflate(
                    reach + f64::from(shadow.offset.x.abs()),
                    reach + f64::from(shadow.offset.y.abs()),
                ),
                shadow.transform,
            )
        }
        PaintFragment::TextShadow(shadow) => {
            let reach = f64::from(
                shadow.blur_radius * 3.0 + shadow.offset.x.abs().max(shadow.offset.y.abs()),
            );
            let bounds = glyph_bounds(&shadow.run);
            (bounds.inflate(reach, reach), shadow.run.transform)
        }
    };
    let device = device_transform(transform, scale).transform_rect_bbox(bounds);
    // Antialiasing reaches one or two pixels past the geometry.
    Some(device.inflate(2.0, 2.0))
}

fn glyph_bounds(run: &aries_layout::PaintGlyphRun) -> Rect {
    let mut glyphs = run.glyphs.iter();
    let Some(first) = glyphs.next() else {
        return Rect::ZERO;
    };
    let mut bounds = Rect::new(
        f64::from(first.x),
        f64::from(first.y),
        f64::from(first.x),
        f64::from(first.y),
    );
    for glyph in glyphs {
        bounds = bounds.union_pt(peniko::kurbo::Point::new(f64::from(glyph.x), f64::from(glyph.y)));
    }
    // Glyphs extend about one em around their origins.
    let em = f64::from(run.font_size) * 1.5 + f64::from(run.glyph_embolden.x.abs());
    bounds.inflate(em, em)
}
