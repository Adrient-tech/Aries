//! GPU layers of one viewport frame.
//!
//! A GPU canvas (WebGL, WebGPU) or hardware-decoded video is painted by the
//! page as a transparent placeholder image whose one pixel carries the layer id
//! (see `aries_gpu_layer::LayerSlot`). `plan` walks the paint snapshot of a
//! frame, finds those placeholders and returns where and how the window must
//! draw each picture: transform, clips (rectangles and rounded or rotated
//! shapes), opacity and paint order, all in CSS pixels of the viewport at the
//! frame's scroll offset.
//!
//! What the window compositor handles, so the layer stays zero-copy:
//! - any 2D affine transform (translate, scale, rotate, skew, flip),
//! - opacity below 1,
//! - rectangular clips, and up to two rounded or rotated rectangle clips
//!   (overflow: hidden with border-radius, clip-path: inset(... round ...)),
//! - painted content after the canvas that overlaps it: the page image is
//!   split into segments at that point (`split`), the layer is drawn between
//!   the segments, so the overlapping content stays on top of it.
//!
//! What still reads pixels back (`LayerSlot::request_pixels`), and why:
//! - filter on an ancestor (blur, drop-shadow, SVG filters): the filter's input
//!   is the whole stacking context, the canvas mixed with its siblings, which
//!   exists only as page raster output; the compositor has no per-context
//!   offscreen of the page content to filter.
//! - blend mode or non-default composite on an ancestor (mix-blend-mode, masks
//!   built from composite layers, mask-image): the result depends on the
//!   backdrop pixels, which are the page raster below the canvas; the layer
//!   would have to be blended into the page raster before the page content
//!   above it, which needs the split page image as a GPU backdrop. Not done.
//! - a clip that is an arbitrary path (clip-path: polygon, SVG clip paths) and
//!   more than two shape clips: the compositor clips with a signed distance to
//!   rounded rectangles only.
//! - a singular transform (scale 0).
//! - more than three content cuts in one frame (each cut is one extra
//!   viewport-sized page image).
//!
//! Assumption to verify against the snapshot builder: every fragment's
//! `transform` maps its local coordinates to the snapshot's projection
//! viewport (this is how `translate_fragment` in the painter treats them), and
//! `snapshot.viewport_to_surface` is a translate + scale for the live viewport.

use std::sync::Arc;

use aries_gpu_layer::{LayerSlot, id_from_placeholder_pixel, lookup_slot};
use aries_layout::{
    PaintBlendMode, PaintColor, PaintCompositeMode, PaintCornerRadii, PaintFragment, PaintRect,
    PaintShape, PaintSnapshot, PaintTransform2D,
};

/// More cuts than this fall back to read-back for the extra layers.
const MAX_CUTS: usize = 3;
/// Rounded or rotated clips a layer can carry.
const MAX_SHAPE_CLIPS: usize = 2;

/// A rounded (or rotated) rectangle that clips a layer.
#[derive(Clone, Debug, PartialEq)]
pub struct ShapeClip {
    /// `[x, y, width, height]` in the clip's own coordinates.
    pub rect: [f32; 4],
    /// Corner radii `[x, y]` for top-left, top-right, bottom-right, bottom-left.
    pub radii: [[f32; 2]; 4],
    /// Maps viewport CSS px to the clip's own coordinates.
    pub inverse: [f64; 6],
}

/// One GPU picture to draw over the page image.
#[derive(Clone)]
pub struct GpuLayer {
    /// Layer id (equals `slot.id()`).
    pub id: u32,
    /// Where the window reads the newest frame of this picture.
    pub slot: Arc<LayerSlot>,
    /// Bounding box `[x, y, width, height]` of the destination in viewport CSS px.
    pub rect: [f32; 4],
    /// Visible part `[x, y, width, height]` in viewport CSS px (the box cut by
    /// every rectangular ancestor clip and the viewport itself).
    pub clip: [f32; 4],
    /// Product of the opacities of all ancestor layers.
    pub opacity: f32,
    /// Position in paint order among the layers of this frame (0 = back).
    pub z: u32,
    /// Destination `[x, y, width, height]` before the transform.
    pub local: [f32; 4],
    /// Maps `local` to viewport CSS px: `[a, b, c, d, e, f]` (CSS matrix order).
    pub transform: [f64; 6],
    /// Rounded or rotated clips (at most two).
    pub shape_clips: Vec<ShapeClip>,
    /// The layer is drawn after this many page-image segments (0 = directly
    /// over the base image).
    pub after_segment: usize,
}

impl GpuLayer {
    /// True when the window can hand the picture straight to the GPU renderer:
    /// scale and translate only, full opacity, no shape clip.
    pub fn is_simple(&self) -> bool {
        let [a, b, c, d, _, _] = self.transform;
        b.abs() < 1e-6
            && c.abs() < 1e-6
            && a > 0.0
            && d > 0.0
            && self.shape_clips.is_empty()
            && self.opacity >= 0.999
    }
}

/// The layers of one frame and the fragment indices where the page image is
/// cut into segments.
#[derive(Clone, Default)]
pub struct LayerPlan {
    pub layers: Vec<GpuLayer>,
    /// Ascending fragment indices. Segment `k` ends after fragment `cuts[k]`;
    /// the last segment runs to the end. `cuts.len() + 1` segments in total.
    pub cuts: Vec<usize>,
}

/// `[x0, y0, x1, y1]`.
type Edges = [f32; 4];

#[derive(Clone)]
struct Scope {
    opacity: f32,
    clip: Option<Edges>,
    shapes: Vec<ShapeClip>,
    /// A layer below cannot be drawn by the window exactly.
    blocked: bool,
}

struct Candidate {
    fragment: usize,
    slot: Arc<LayerSlot>,
    rect: Edges,
    visible: Edges,
    opacity: f32,
    local: [f32; 4],
    transform: [f64; 6],
    shapes: Vec<ShapeClip>,
    blocked: bool,
}

/// Plan the layers of `snapshot`, back to front. Empty when layers are off.
pub fn plan(snapshot: &PaintSnapshot) -> LayerPlan {
    if !aries_gpu_layer::enabled() {
        return LayerPlan::default();
    }
    let to_surface = snapshot.viewport_to_surface;
    let surface = [0.0, 0.0, snapshot.viewport.css_width as f32, snapshot.viewport.css_height as f32];
    let mut scopes = vec![Scope { opacity: 1.0, clip: None, shapes: Vec::new(), blocked: false }];
    let mut candidates: Vec<Candidate> = Vec::new();

    for (index, fragment) in snapshot.fragments.iter().enumerate() {
        let scope = scopes.last().expect("root scope").clone();
        match fragment {
            PaintFragment::PushLayer { opacity, blend_mode, composite, clip, transform, filter } => {
                let mut next = scope;
                next.opacity *= opacity.clamp(0.0, 1.0);
                // Why these stay on read-back: see the module comment.
                if *blend_mode != PaintBlendMode::Normal
                    || *composite != PaintCompositeMode::SrcOver
                    || filter.is_some()
                {
                    next.blocked = true;
                }
                narrow(&mut next, clip, to_surface.concatenate(*transform));
                scopes.push(next);
            }
            PaintFragment::PushClip { shape, transform } => {
                let mut next = scope;
                narrow(&mut next, shape, to_surface.concatenate(*transform));
                scopes.push(next);
            }
            PaintFragment::PopLayer => {
                if scopes.len() > 1 {
                    scopes.pop();
                }
            }
            PaintFragment::Image(image) => {
                let Some(slot) = snapshot
                    .image(image.image)
                    .and_then(|resource| id_from_placeholder_pixel(&resource.image.rgba))
                    .and_then(lookup_slot)
                else {
                    continue;
                };
                let full = to_surface.concatenate(image.transform);
                let (Some(rect), true) = (bounds_of(full, image.destination), invertible(full)) else {
                    slot.request_pixels();
                    continue;
                };
                let viewport = scope.clip.map_or(surface, |clip| intersect(clip, surface));
                let dest = image.destination;
                candidates.push(Candidate {
                    fragment: index,
                    slot,
                    rect,
                    visible: intersect(rect, viewport),
                    opacity: scope.opacity,
                    local: [dest.x, dest.y, dest.width, dest.height],
                    transform: full.coefficients,
                    shapes: scope.shapes.clone(),
                    blocked: scope.blocked,
                });
            }
            _ => {}
        }
    }

    // Which usable layers have something painted over them afterwards?
    let usable: Vec<bool> = candidates
        .iter()
        .map(|candidate| !candidate.blocked && !candidate.slot.pixels_requested())
        .collect();
    let mut cuts = Vec::new();
    let mut cut_layer = vec![false; candidates.len()];
    for (position, candidate) in candidates.iter().enumerate() {
        if !usable[position] {
            continue;
        }
        let visible = candidate.visible;
        if visible[2] <= visible[0] || visible[3] <= visible[1] {
            continue;
        }
        let later_layer = candidates[position + 1..]
            .iter()
            .enumerate()
            .any(|(offset, other)| usable[position + 1 + offset] && overlaps(other.visible, visible));
        if later_layer || covered_later(snapshot, candidate.fragment, visible, to_surface) {
            if cuts.len() < MAX_CUTS {
                cuts.push(candidate.fragment);
                cut_layer[position] = true;
            } else {
                candidate.slot.request_pixels();
            }
        }
    }

    let segments = cuts.len();
    let mut layers = Vec::new();
    for (position, candidate) in candidates.into_iter().enumerate() {
        if !usable[position] || candidate.slot.pixels_requested() {
            // Blocked layers read pixels back (the placeholder was only a
            // stand-in for this one frame).
            candidate.slot.request_pixels();
            continue;
        }
        // A layer with a cut sits between its two segments; a layer that
        // nothing covers goes above everything.
        let after_segment = if cut_layer[position] {
            cuts.iter().position(|cut| *cut == candidate.fragment).map_or(segments, |index| index)
        } else {
            segments
        };
        layers.push(GpuLayer {
            id: candidate.slot.id(),
            slot: candidate.slot,
            rect: size_of(candidate.rect),
            clip: size_of(candidate.visible),
            opacity: candidate.opacity,
            z: layers.len() as u32,
            local: candidate.local,
            transform: candidate.transform,
            shape_clips: candidate.shapes,
            after_segment,
        });
    }
    LayerPlan { layers, cuts }
}

/// Cut `snapshot` after each fragment index in `cuts` (ascending). Returns
/// `cuts.len() + 1` snapshots. Segment 0 keeps the page background; the others
/// start transparent so they can be drawn over a layer. Each segment replays
/// the layer and clip fragments that are open at its start and closes the ones
/// open at its end, so every segment is a balanced fragment stream.
pub fn split(snapshot: &PaintSnapshot, cuts: &[usize]) -> Vec<PaintSnapshot> {
    let mut segments = Vec::with_capacity(cuts.len() + 1);
    let mut open: Vec<PaintFragment> = Vec::new();
    let mut current: Vec<PaintFragment> = Vec::new();
    let mut next_cut = cuts.iter().copied().peekable();
    for (index, fragment) in snapshot.fragments.iter().enumerate() {
        current.push(fragment.clone());
        match fragment {
            PaintFragment::PushLayer { .. } | PaintFragment::PushClip { .. } => open.push(fragment.clone()),
            PaintFragment::PopLayer => {
                open.pop();
            }
            _ => {}
        }
        if next_cut.peek() == Some(&index) {
            next_cut.next();
            current.extend(open.iter().map(|_| PaintFragment::PopLayer));
            segments.push(std::mem::take(&mut current));
            current.extend(open.iter().cloned());
        }
    }
    segments.push(current);
    segments
        .into_iter()
        .enumerate()
        .map(|(position, fragments)| {
            let mut part = snapshot.clone();
            part.fragments = fragments;
            if position > 0 {
                part.canvas_color = PaintColor::TRANSPARENT;
            }
            part
        })
        .collect()
}

/// One rasterized overlay segment: premultiplied BGRA, viewport sized.
#[derive(Clone)]
pub struct OverlaySegment {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<Vec<u8>>,
    /// Changes whenever `pixels` changes.
    pub version: u64,
}

/// Rasterizes the segments above the base image, reusing the previous result
/// of a segment whose snapshot did not change.
#[cfg(feature = "aries")]
#[derive(Default)]
pub struct OverlayRaster {
    previous: Vec<Option<(PaintSnapshot, OverlaySegment)>>,
    version: u64,
}

#[cfg(feature = "aries")]
impl OverlayRaster {
    /// `segments[0]` is the base (rasterized by the caller); the rest are
    /// returned as overlays, in order. A segment that fails to raster is empty.
    pub fn render(&mut self, segments: &[PaintSnapshot]) -> Vec<Option<OverlaySegment>> {
        self.previous.resize_with(segments.len().saturating_sub(1), || None);
        let mut output = Vec::new();
        for (slot, segment) in self.previous.iter_mut().zip(segments.iter().skip(1)) {
            if let Some((snapshot, done)) = slot
                && snapshot == segment
            {
                output.push(Some(done.clone()));
                continue;
            }
            let rendered = self.version.checked_add(1).and_then(|version| {
                let layout = aries_paint::raster_buffer_layout(
                    segment.surface.css_width,
                    segment.surface.css_height,
                    segment.surface.device_scale,
                )
                .ok()?;
                let mut pixels = vec![0u8; layout.byte_len];
                aries_paint::raster_snapshot_rows_into(
                    segment,
                    &mut pixels,
                    aries_paint::RasterPixelFormat::Bgra8,
                    0..layout.height,
                )
                .ok()?;
                // GPUI's image sprites are premultiplied; the raster output is
                // straight alpha.
                for pixel in pixels.as_chunks_mut::<4>().0 {
                    let alpha = u16::from(pixel[3]);
                    if alpha != 255 {
                        for channel in &mut pixel[..3] {
                            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
                        }
                    }
                }
                self.version = version;
                Some(OverlaySegment {
                    width: layout.width,
                    height: layout.height,
                    pixels: Arc::new(pixels),
                    version,
                })
            });
            *slot = rendered.clone().map(|done| (segment.clone(), done));
            output.push(rendered);
        }
        output
    }
}

// --- geometry --------------------------------------------------------------------

fn size_of(edges: Edges) -> [f32; 4] {
    [edges[0], edges[1], (edges[2] - edges[0]).max(0.0), (edges[3] - edges[1]).max(0.0)]
}

fn intersect(a: Edges, b: Edges) -> Edges {
    let edges = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    // Keep an empty result empty (not negative).
    [edges[0], edges[1], edges[2].max(edges[0]), edges[3].max(edges[1])]
}

fn overlaps(a: Edges, b: Edges) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn invertible(transform: PaintTransform2D) -> bool {
    transform.is_finite() && transform.inverse().is_some()
}

/// Bounding box of `rect` mapped by `transform`.
fn bounds_of(transform: PaintTransform2D, rect: PaintRect) -> Option<Edges> {
    if !transform.is_finite() {
        return None;
    }
    let bounds = transform.map_rect(rect).bounding_rect();
    Some([bounds.x, bounds.y, bounds.x + bounds.width, bounds.y + bounds.height])
}

fn is_axis_aligned(transform: PaintTransform2D) -> bool {
    let [a, b, c, d, _, _] = transform.coefficients;
    transform.is_finite() && b.abs() < 1e-6 && c.abs() < 1e-6 && a > 0.0 && d > 0.0
}

/// Apply a clip shape to `scope`: a rectangle becomes part of the bounding clip,
/// a rounded or rotated rectangle becomes a shape clip for the compositor,
/// anything else blocks the layers inside.
fn narrow(scope: &mut Scope, shape: &PaintShape, transform: PaintTransform2D) {
    let (rect, radii) = match shape {
        PaintShape::Rect(rect) => (*rect, PaintCornerRadii::ZERO),
        PaintShape::RoundedRect { rect, radii } => (*rect, *radii),
        PaintShape::Path(_) => {
            scope.blocked = true;
            return;
        }
    };
    let Some(edges) = bounds_of(transform, rect) else {
        scope.blocked = true;
        return;
    };
    scope.clip = Some(scope.clip.map_or(edges, |clip| intersect(clip, edges)));
    if radii == PaintCornerRadii::ZERO && is_axis_aligned(transform) {
        return;
    }
    let (Some(inverse), true) = (transform.inverse(), scope.shapes.len() < MAX_SHAPE_CLIPS) else {
        scope.blocked = true;
        return;
    };
    let corner = |radius: aries_layout::PaintCornerRadius| [radius.x, radius.y];
    scope.shapes.push(ShapeClip {
        rect: [rect.x, rect.y, rect.width, rect.height],
        radii: [
            corner(radii.top_left),
            corner(radii.top_right),
            corner(radii.bottom_right),
            corner(radii.bottom_left),
        ],
        inverse: inverse.coefficients,
    });
}

/// True when something painted after fragment `after` overlaps `visible`.
/// Unknown shapes count as overlapping.
fn covered_later(
    snapshot: &PaintSnapshot,
    after: usize,
    visible: Edges,
    to_surface: PaintTransform2D,
) -> bool {
    snapshot.fragments[after + 1..].iter().any(|fragment| {
        match fragment_edges(snapshot, fragment, to_surface) {
            Painted::Nothing => false,
            Painted::Unknown => true,
            Painted::Area(edges) => overlaps(edges, visible),
        }
    })
}

enum Painted {
    /// Structure only (layers, clips) or another canvas placeholder.
    Nothing,
    Unknown,
    Area(Edges),
}

fn mapped(transform: PaintTransform2D, rect: PaintRect) -> Painted {
    bounds_of(transform, rect).map_or(Painted::Unknown, Painted::Area)
}

fn grow(painted: Painted, by: f32) -> Painted {
    match painted {
        Painted::Area(edges) => Painted::Area([edges[0] - by, edges[1] - by, edges[2] + by, edges[3] + by]),
        other => other,
    }
}

fn fragment_edges(
    snapshot: &PaintSnapshot,
    fragment: &PaintFragment,
    to_surface: PaintTransform2D,
) -> Painted {
    match fragment {
        PaintFragment::PushLayer { .. } | PaintFragment::PushClip { .. } | PaintFragment::PopLayer => {
            Painted::Nothing
        }
        PaintFragment::Fill { shape, transform, .. } => mapped(to_surface.concatenate(*transform), shape.bounds()),
        PaintFragment::Stroke(stroke) => grow(
            mapped(to_surface.concatenate(stroke.transform), stroke.path.bounds),
            stroke.width,
        ),
        PaintFragment::Border { rect, transform, .. } => mapped(to_surface.concatenate(*transform), *rect),
        PaintFragment::BoxShadow(shadow) => grow(
            mapped(to_surface.concatenate(shadow.transform), shadow.rect),
            shadow.blur_radius + shadow.spread_radius.abs() + shadow.offset.x.abs().max(shadow.offset.y.abs()),
        ),
        PaintFragment::TextDecoration(line) => mapped(
            to_surface.concatenate(line.transform),
            PaintRect::new(line.x, line.y - line.thickness, line.width, line.thickness * 3.0),
        ),
        PaintFragment::GlyphRun(run) => glyph_edges(to_surface, run, 0.0),
        PaintFragment::TextShadow(shadow) => {
            glyph_edges(to_surface, &shadow.run, shadow.blur_radius + shadow.offset.x.abs().max(shadow.offset.y.abs()))
        }
        PaintFragment::Image(image) => {
            // Another picture's placeholder paints nothing.
            let placeholder = snapshot
                .image(image.image)
                .is_some_and(|resource| id_from_placeholder_pixel(&resource.image.rgba).is_some());
            if placeholder {
                Painted::Nothing
            } else {
                mapped(to_surface.concatenate(image.transform), image.destination)
            }
        }
        PaintFragment::SvgImage(image) => mapped(to_surface.concatenate(image.transform), image.destination),
        _ => Painted::Unknown,
    }
}

fn glyph_edges(to_surface: PaintTransform2D, run: &aries_layout::PaintGlyphRun, extra: f32) -> Painted {
    let mut glyphs = run.glyphs.iter();
    let Some(first) = glyphs.next() else {
        return Painted::Nothing;
    };
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for glyph in glyphs {
        x0 = x0.min(glyph.x);
        x1 = x1.max(glyph.x);
        y0 = y0.min(glyph.y);
        y1 = y1.max(glyph.y);
    }
    // A glyph reaches about one em around its baseline origin.
    let em = run.font_size;
    let rect = PaintRect::new(x0 - em, y0 - em, (x1 - x0) + 2.0 * em, 2.0 * em);
    grow(mapped(to_surface.concatenate(run.transform), rect), extra)
}
