mod background;
mod border;
mod clip_path;
mod cull;
pub(crate) mod filters;
mod form_controls;
mod geometry;
mod image;
mod inline_boxes;
mod links;
mod mask;
mod plane3d;
mod scrollbar;
mod table;
mod text;

use std::{collections::HashMap, fmt::Debug, hash::Hash};

use background::{project_background_color, project_background_layers};
use border::{BorderImageGeometry, border_image_area, project_box_border};
use clip_path::{ClipPathUnsupported, clip_path_is_even_odd_polygon, project_clip_path};
use cull::{PaintCullPlan, PaintCullRegion};
use filters::{expanded_filter_clip, project_filters};
use form_controls::project_form_control_appearance;
use geometry::{BoxAreas, BoxModelBox, canonical_shape, inset_radii};
use image::project_replaced_image;
use inline_boxes::{InlineBorderImages, inline_border_images, project_inline_box_fragments};
use mask::{CssMaskPlan, inspect_css_mask, project_css_mask};
use scrollbar::project_scrollbars;
use style::values::generics::image::GenericImage;
use table::project_collapsed_table_borders;
use text::{
    InlineTextPaint, TextClipMaskScope, project_selection, project_text, project_text_clip_mask,
};

use crate::{
    LayoutBoxId, LayoutClipChainId, LayoutClipKind, LayoutElementCategory, LayoutError,
    LayoutFormControlKind, LayoutImageContent, LayoutInputControlKind, LayoutOutputBoxId,
    LayoutRect, LayoutReplacedKind, LayoutWorld, PaintColor, PaintDiagnostic,
    PaintDiagnosticSeverity, PaintEdgeSizes, PaintFragment, PaintPixelGrid, PaintShape,
    PaintSnapshot, PaintTransform2D,
    capture::ResolvedPaintCapture,
    projection::{PaintProjection, PaintSpace},
    stacking::PaintOrderEvent,
};

#[derive(Clone, Debug, Default)]
struct ContextPaintState {
    effect_layers: usize,
    filter_output_clips: usize,
    mask_layer: bool,
    clip_path_layer: bool,
    /// `clip-path: polygon(evenodd, ...)` painted as a DestIn layer.
    even_odd_clip_layer: bool,
    /// `clip-path: url()` resolved to an SVG `<clipPath>`.
    url_clip: Option<std::sync::Arc<crate::svg::SvgClip>>,
    /// The context is drawn as a CSS 3D plane (exact perspective / depth
    /// sorting).
    plane_layer: bool,
    /// The context is recorded as a compositor layer candidate.
    layer: Option<PendingLayer>,
    /// Content of this context cannot be lifted out to its own layer: the
    /// context applies an effect to it that only its own pixels carry.
    blocks_layers: bool,
}

/// A compositor layer candidate whose stacking context is still open.
#[derive(Clone, Debug)]
struct PendingLayer {
    record: crate::PaintLayerRecord,
}

/// Stable key of a box's source node, the same in every paint of the page.
/// The page side computes the same key for the node to name its layer.
pub fn paint_layer_key<N: Hash>(source: &N) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    source.hash(&mut hasher);
    hasher.finish()
}

/// Why a stacking context may be a compositor layer, if it may.
fn layer_kind<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    transform: crate::LayoutTransform2D,
) -> Option<crate::PaintLayerKind>
where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    let style = &layout_box.style;
    if style.blend_mode() != crate::PaintBlendMode::Normal {
        return None;
    }
    match style.position() {
        crate::LayoutPosition::Fixed => return Some(crate::PaintLayerKind::Fixed),
        // Sticky to the root or to an inner scroll container; the record says
        // which (`PaintStickyRecord::scroller`). The layer plan parents an
        // inner one under its scroller's layer.
        crate::LayoutPosition::Sticky => return Some(crate::PaintLayerKind::Sticky),
        _ => {}
    }
    let index = projection.world.boxes.index_of(id);
    if id != projection.world.root && projection.scroll_extent(index).is_scroll_container {
        return Some(crate::PaintLayerKind::Scroller);
    }
    if style.will_change_compositing() {
        return Some(crate::PaintLayerKind::WillChange);
    }
    (style.opacity() < 1.0 || transform != crate::LayoutTransform2D::IDENTITY)
        .then_some(crate::PaintLayerKind::Effect)
}

/// True when no scroll container other than the root lies between a sticky
/// box and the root: then the root scroller is the one it sticks to.
fn sticks_to_root<N>(projection: &PaintProjection<'_, N>, id: LayoutBoxId) -> bool
where
    N: Copy + Debug + Eq + Hash,
{
    let root = projection.world.root;
    let mut ancestor = projection.world.boxes[id].parent;
    let mut remaining = projection.world.boxes.len();
    while let Some(candidate) = ancestor {
        if candidate == root {
            return true;
        }
        if remaining == 0 {
            return false;
        }
        remaining -= 1;
        if projection
            .scroll_extent(projection.world.boxes.index_of(candidate))
            .is_scroll_container
        {
            return false;
        }
        ancestor = projection.world.boxes[candidate].parent;
    }
    true
}

fn scroll_record<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    space: PaintSpace,
    snapshot: &PaintSnapshot,
) -> crate::PaintScrollRecord
where
    N: Copy + Debug + Eq + Hash,
{
    let index = projection.world.boxes.index_of(id);
    let extent = projection.scroll_extent(index);
    let point = |p: crate::LayoutPoint| crate::PaintPoint::new(p.x, p.y);
    // Its own overflow clip, as `push_clip_node` paints it.
    let clip = projection
        .clip_chain
        .iter()
        .position(|node| matches!(node.kind, LayoutClipKind::Overflow(owner) if owner.index() == index))
        .map(|node| {
            let mut scratch = PaintSnapshot::new(snapshot.viewport, snapshot.canvas_color);
            scratch.viewport_to_surface = snapshot.viewport_to_surface;
            scratch.surface = snapshot.surface;
            push_clip_node(projection, LayoutClipChainId::from_index(node), &mut scratch);
            scratch.fragments.pop()
        })
        .flatten();
    crate::PaintScrollRecord {
        offset: point(extent.applied_offset),
        min: point(extent.minimum_offset),
        max: point(extent.maximum_offset),
        allow_x: extent.allows_user_scroll_x,
        allow_y: extent.allows_user_scroll_y,
        chain_x: extent.allows_scroll_chaining[0],
        chain_y: extent.allows_scroll_chaining[1],
        port: space.local_transform().map_rect(extent.scrollport).bounding_rect(),
        content_size: crate::PaintSize::new(extent.scroll_size.width, extent.scroll_size.height),
        clip,
    }
}

/// The root scroller's policy: its content extent and whether input may move
/// it. The window uses this to lock scrolling while a page shows a modal with
/// `overflow: hidden` on the viewport, where content is still taller than the
/// viewport but must not move.
fn root_scroll_record<N>(
    projection: &PaintProjection<'_, N>,
    snapshot: &PaintSnapshot,
    viewport_to_surface: PaintTransform2D,
) -> Option<crate::PaintScrollRecord>
where
    N: Copy + Debug + Eq + Hash,
{
    let root = projection.world.root;
    let index = projection.world.boxes.index_of(root);
    let space = projection.paint_spaces[projection.geometry(index).coordinate_space.index()]
        .with_outer_transform(viewport_to_surface);
    Some(scroll_record(projection, root, space, snapshot))
}

/// Snap positions of every scroll container with `scroll-snap-type`, built
/// with the page's own snap solver.
fn snap_records<N>(projection: &PaintProjection<'_, N>) -> Vec<crate::PaintSnapRecord>
where
    N: Copy + Debug + Eq + Hash,
{
    use crate::projection::scroll_snap::{
        SnapAlign, SnapArea, SnapAxes, SnapContainer, SnapInsets, SnapSolver, SnapStrictness,
    };
    use style_traits::ToCss;
    let world = projection.world;
    let root = world.root;
    // Scroll containers with a snap type, by box index.
    let mut containers: HashMap<usize, (SnapContainer, Vec<SnapArea>)> = HashMap::new();
    for index in 0..world.boxes.len() {
        let id = world.boxes.id_at(index);
        let extent = projection.scroll_extent(index);
        if !(extent.is_scroll_container || id == root) {
            continue;
        }
        let Some(computed) = world.boxes[id].style.aries_style_computed_values() else { continue };
        let kind = computed.get_box().scroll_snap_type.to_css_string();
        if kind == "none" || kind.is_empty() {
            continue;
        }
        let words: Vec<&str> = kind.split_whitespace().collect();
        let axes = match words.first().copied() {
            Some("x") | Some("inline") => SnapAxes { x: true, y: false },
            Some("y") | Some("block") => SnapAxes { x: false, y: true },
            Some("both") => SnapAxes { x: true, y: true },
            _ => SnapAxes::NONE,
        };
        let strictness =
            if words.get(1) == Some(&"mandatory") { SnapStrictness::Mandatory } else { SnapStrictness::Proximity };
        let port = extent.scrollport;
        let padding = computed.get_padding();
        let inset = |value: String, basis: f32| -> f32 {
            if let Some(px) = value.strip_suffix("px") {
                px.trim().parse().unwrap_or(0.0)
            } else if let Some(pct) = value.strip_suffix('%') {
                pct.trim().parse::<f32>().unwrap_or(0.0) / 100.0 * basis
            } else {
                0.0
            }
        };
        let insets = SnapInsets {
            top: inset(padding.scroll_padding_top.to_css_string(), port.height),
            right: inset(padding.scroll_padding_right.to_css_string(), port.width),
            bottom: inset(padding.scroll_padding_bottom.to_css_string(), port.height),
            left: inset(padding.scroll_padding_left.to_css_string(), port.width),
        };
        containers.insert(
            index,
            (
                SnapContainer {
                    axes,
                    strictness,
                    scrollport_width: port.width,
                    scrollport_height: port.height,
                    padding: insets,
                    min_offset: (extent.minimum_offset.x, extent.minimum_offset.y),
                    max_offset: (extent.maximum_offset.x, extent.maximum_offset.y),
                },
                Vec::new(),
            ),
        );
    }
    if containers.is_empty() {
        return Vec::new();
    }
    let align = |word: Option<&str>| match word {
        Some("start") => SnapAlign::Start,
        Some("center") => SnapAlign::Center,
        Some("end") => SnapAlign::End,
        _ => SnapAlign::None,
    };
    for index in 0..world.boxes.len() {
        let id = world.boxes.id_at(index);
        let Some(computed) = world.boxes[id].style.aries_style_computed_values() else { continue };
        let snap_align = computed.get_box().scroll_snap_align.to_css_string();
        if snap_align == "none" || snap_align.is_empty() {
            continue;
        }
        // Nearest scroll container (the root ends the walk).
        let mut ancestor = world.boxes[id].parent;
        let mut owner = None;
        while let Some(candidate) = ancestor {
            let candidate_index = world.boxes.index_of(candidate);
            if candidate == root || projection.scroll_extent(candidate_index).is_scroll_container {
                owner = Some(candidate_index);
                break;
            }
            ancestor = world.boxes[candidate].parent;
        }
        let Some(owner) = owner else { continue };
        let Some((_, areas)) = containers.get_mut(&owner) else { continue };
        let words: Vec<&str> = snap_align.split_whitespace().collect();
        // `scroll-snap-align: <block> [<inline>]`, horizontal writing mode.
        let align_y = align(words.first().copied());
        let align_x = align(words.get(1).copied().or(words.first().copied()));
        let margin = computed.get_margin();
        let px = |value: String| value.strip_suffix("px").and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(0.0);
        let (top, right, bottom, left) = (
            px(margin.scroll_margin_top.to_css_string()),
            px(margin.scroll_margin_right.to_css_string()),
            px(margin.scroll_margin_bottom.to_css_string()),
            px(margin.scroll_margin_left.to_css_string()),
        );
        let geometry = projection.geometry(index);
        let origin = geometry.layout_origin_in_document;
        let owner_geometry = projection.geometry(owner);
        let owner_origin = if world.boxes.id_at(owner) == root {
            crate::LayoutPoint::ZERO
        } else {
            let port = projection.scroll_extent(owner).scrollport;
            crate::LayoutPoint::new(
                owner_geometry.layout_origin_in_document.x + port.x,
                owner_geometry.layout_origin_in_document.y + port.y,
            )
        };
        let size = world.boxes[id].final_layout.size;
        areas.push(SnapArea {
            id: index as u64,
            x: origin.x - owner_origin.x - left,
            y: origin.y - owner_origin.y - top,
            width: size.width + left + right,
            height: size.height + top + bottom,
            align_x,
            align_y,
            stop_always: computed.get_box().scroll_snap_stop.to_css_string() == "always",
        });
    }
    containers
        .into_iter()
        .filter_map(|(index, (container, areas))| {
            let solver = SnapSolver::new(&container, &areas);
            if solver.is_empty() {
                return None;
            }
            let id = world.boxes.id_at(index);
            let key = if id == root { 0 } else { paint_layer_key(&world.boxes[id].source()?) };
            let (mandatory, x, y, port) = solver.export();
            Some(crate::PaintSnapRecord { key, mandatory, x, y, port })
        })
        .collect()
}

/// The nearest scroll container above a sticky box, unless it is the root.
fn sticky_scroll_container<N>(projection: &PaintProjection<'_, N>, id: LayoutBoxId) -> Option<LayoutBoxId>
where
    N: Copy + Debug + Eq + Hash,
{
    if sticks_to_root(projection, id) {
        return None;
    }
    let root = projection.world.root;
    let mut ancestor = projection.world.boxes[id].parent;
    let mut remaining = projection.world.boxes.len();
    while let Some(candidate) = ancestor {
        if candidate == root || remaining == 0 {
            return None;
        }
        remaining -= 1;
        if projection
            .scroll_extent(projection.world.boxes.index_of(candidate))
            .is_scroll_container
        {
            return Some(candidate);
        }
        ancestor = projection.world.boxes[candidate].parent;
    }
    None
}

fn sticky_record<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    viewport_to_surface: crate::LayoutTransform2D,
) -> Option<crate::PaintStickyRecord>
where
    N: Copy + Debug + Eq + Hash,
{
    use taffy::MaybeResolve;
    let layout_box = &projection.world.boxes[id];
    let inset = layout_box.style.sticky_inset();
    let resolve = crate::style::resolve_aries_style_calc_value;
    let width = projection.viewport.css_width as f32;
    let height = projection.viewport.css_height as f32;
    let parent = layout_box.layout_parent.or(layout_box.parent)?;
    let geometry = projection.geometry(projection.world.boxes.index_of(parent));
    let space = projection.paint_spaces[geometry.coordinate_space.index()]
        .with_outer_transform(viewport_to_surface);
    let container = space
        .local_transform()
        .map_rect(BoxAreas::for_box(projection, parent).padding_rect)
        .bounding_rect();
    let normal_origin = projection
        .geometry(projection.world.boxes.index_of(id))
        .layout_origin_in_document;
    let scroller = sticky_scroll_container(projection, id).and_then(|scroller| {
        let index = projection.world.boxes.index_of(scroller);
        let key = paint_layer_key(&projection.world.boxes[scroller].source()?);
        let port = projection.scroll_extent(index).scrollport;
        let owner = projection.geometry(index).layout_origin_in_document;
        // Scroll-content origin of the container in document layout pixels.
        let (content_x, content_y) = (owner.x + port.x, owner.y + port.y);
        let parent_geometry = projection.geometry(projection.world.boxes.index_of(parent));
        let padding = parent_geometry.padding_box;
        let parent_origin = parent_geometry.layout_origin_in_document;
        Some(crate::PaintStickyScroller {
            key,
            normal_origin: crate::PaintPoint::new(normal_origin.x - content_x, normal_origin.y - content_y),
            container: crate::PaintRect::new(
                parent_origin.x + padding.x - content_x,
                parent_origin.y + padding.y - content_y,
                padding.width,
                padding.height,
            ),
            top: inset.top.maybe_resolve(port.height, resolve),
            right: inset.right.maybe_resolve(port.width, resolve),
            bottom: inset.bottom.maybe_resolve(port.height, resolve),
            left: inset.left.maybe_resolve(port.width, resolve),
        })
    });
    Some(crate::PaintStickyRecord {
        top: inset.top.maybe_resolve(height, resolve),
        right: inset.right.maybe_resolve(width, resolve),
        bottom: inset.bottom.maybe_resolve(height, resolve),
        left: inset.left.maybe_resolve(width, resolve),
        container,
        normal_origin: crate::PaintPoint::new(normal_origin.x, normal_origin.y),
        scroller,
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PaintProjectionMetrics {
    pub(crate) event_count: usize,
    pub(crate) culled_event_count: usize,
    pub(crate) text_line_count: usize,
    pub(crate) culled_text_line_count: usize,
}

pub(crate) struct PaintProjectionResult {
    pub(crate) snapshot: PaintSnapshot,
    pub(crate) metrics: PaintProjectionMetrics,
}

/// Paint-property-tree cursor for clips within a stacking context.
///
/// Projection gives every clip a stable chain node. Keep
/// the common prefix active across adjacent paint-order events instead of
/// serializing the complete ancestor chain around every box fragment. The
/// cursor is cleared at stacking-context boundaries so effect/mask layers keep
/// their original nesting contract.
#[derive(Default)]
struct ActivePaintClipChain {
    nodes: Vec<LayoutClipChainId>,
    /// Parallel to `nodes`: the scroll container whose overflow clip the node
    /// is, and the fragment index where its `PushClip` went.
    tracks: Vec<Option<(usize, usize)>>,
    /// Finished runs under a scroll container's overflow clip (box index,
    /// `PushClip` through `PopLayer`).
    done: Vec<(usize, std::ops::Range<usize>)>,
    filter_output_clips: Vec<LayoutOutputBoxId>,
}

impl ActivePaintClipChain {
    fn pop_to(&mut self, keep: usize, snapshot: &mut PaintSnapshot) {
        while self.nodes.len() > keep {
            snapshot.push_fragment(PaintFragment::PopLayer);
            self.nodes.pop();
            if let Some(Some((owner, start))) = self.tracks.pop() {
                self.done.push((owner, start..snapshot.fragments.len()));
            }
        }
    }

    /// Moves the finished scroll-container runs into `runs`, by box index.
    fn drain_runs(&mut self, runs: &mut HashMap<usize, Vec<std::ops::Range<usize>>>) {
        for (owner, range) in self.done.drain(..) {
            runs.entry(owner).or_default().push(range);
        }
    }

    fn transition_to<N>(
        &mut self,
        projection: &PaintProjection<'_, N>,
        clip: Option<LayoutClipChainId>,
        snapshot: &mut PaintSnapshot,
    ) where
        N: Copy + Debug + Eq + Hash,
    {
        let next = paint_clip_chain(projection, clip, &self.filter_output_clips);
        let common_prefix = self
            .nodes
            .iter()
            .zip(&next)
            .take_while(|(current, next)| current == next)
            .count();
        self.pop_to(common_prefix, snapshot);
        for id in next.into_iter().skip(common_prefix) {
            let start = snapshot.fragments.len();
            push_clip_node(projection, id, snapshot);
            let track = match projection.clip_chain[id.index()].kind {
                LayoutClipKind::Overflow(owner)
                    if owner.index() != projection.world.boxes.index_of(projection.world.root)
                        && projection.scroll_extent(owner.index()).is_scroll_container =>
                {
                    Some((owner.index(), start))
                }
                _ => None,
            };
            self.nodes.push(id);
            self.tracks.push(track);
        }
    }

    fn clear(&mut self, snapshot: &mut PaintSnapshot) {
        self.pop_to(0, snapshot);
    }

    fn push_filter_output_clips<N>(
        &mut self,
        projection: &PaintProjection<'_, N>,
        clip: Option<LayoutClipChainId>,
        snapshot: &mut PaintSnapshot,
    ) -> usize
    where
        N: Copy + Debug + Eq + Hash,
    {
        let previous_count = self.filter_output_clips.len();
        for id in paint_clip_chain(projection, clip, &self.filter_output_clips) {
            if let LayoutClipKind::CssRect(owner) = projection.clip_chain[id.index()].kind {
                push_clip_node(projection, id, snapshot);
                self.filter_output_clips.push(owner);
            }
        }
        self.filter_output_clips.len() - previous_count
    }

    fn pop_filter_output_clips(&mut self, count: usize, snapshot: &mut PaintSnapshot) {
        pop_clips(count, snapshot);
        self.filter_output_clips
            .truncate(self.filter_output_clips.len() - count);
    }
}

impl PaintSpace {
    /// Snap to the device pixel grid before applying property transforms.
    /// The result is still in CSS pixels and includes the paint offset.
    fn pixel_snapped_rect(self, rect: LayoutRect, grid: PaintPixelGrid) -> Option<LayoutRect> {
        grid.snap_rect(self.pre_transform_rect(rect))
    }

    fn local_rect(self, rect: LayoutRect) -> LayoutRect {
        LayoutRect {
            x: rect.x - self.paint_offset.x,
            y: rect.y - self.paint_offset.y,
            ..rect
        }
    }

    fn pixel_snapped_box_shape(
        self,
        shape: PaintShape,
        grid: PaintPixelGrid,
    ) -> Option<PaintShape> {
        match shape {
            PaintShape::Rect(rect) => self.pixel_snapped_rect(rect, grid).map(PaintShape::Rect),
            PaintShape::RoundedRect { rect, radii } => self
                .pixel_snapped_rect(rect, grid)
                .map(|rect| PaintShape::RoundedRect { rect, radii }),
            // BoxAreas only constructs rectilinear or rounded box geometry.
            // Arbitrary paths retain their own authored coordinate contract.
            PaintShape::Path(_) => None,
        }
    }

    fn pixel_snapped_box_clip(self, shape: PaintShape, grid: PaintPixelGrid) -> PaintShape {
        self.pixel_snapped_box_shape(shape, grid)
            .unwrap_or(PaintShape::Rect(LayoutRect::ZERO))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnavailableReplacedContentPaint {
    OpaquePlaceholder,
    // A newly-created HTML canvas is transparent black. Until its backing
    // store becomes an owned paint resource, preserve that clear state instead
    // of inventing opaque content that CSS filters can amplify.
    TransparentCanvas,
}

pub(crate) use links::LinkProjection;

pub(crate) fn project_paint_snapshot<N>(
    projection: &PaintProjection<'_, N>,
    capture: ResolvedPaintCapture,
    content_size: crate::LayoutSize,
    links: Option<LinkProjection>,
    parent_cull_rect: Option<crate::LayoutRect>,
    paint_frame: &mut dyn FnMut(
        LayoutBoxId,
        Option<crate::LayoutRect>,
    ) -> Result<Option<PaintSnapshot>, LayoutError>,
) -> Result<PaintProjectionResult, LayoutError>
where
    N: Copy + Debug + Eq + Hash,
{
    let root = projection.world.root;
    let (canvas_color, propagated_background) = if capture.include_backgrounds {
        canvas_background(projection.world, root, capture.base_background_color)
    } else {
        (capture.base_background_color, None)
    };
    let mut snapshot = PaintSnapshot::new(projection.viewport, canvas_color);
    snapshot.retain_text_semantics = links.is_some();
    snapshot.surface = capture.surface;
    snapshot.raster_crop = capture.raster_crop;
    snapshot.viewport_to_surface = capture.viewport_to_surface;
    snapshot.content_size = content_size;
    snapshot
        .diagnostics
        .extend_from_slice(projection.diagnostics);
    let inline_images = inline_border_images(projection);
    let cull_plan = PaintCullPlan::build(projection, &inline_images);
    let mut metrics = PaintProjectionMetrics {
        event_count: projection.metadata.events.len(),
        ..PaintProjectionMetrics::default()
    };
    let mut current_cull =
        PaintCullRegion::for_capture(capture.viewport_rect, snapshot.pixel_grid());
    if let Some(rect) = parent_cull_rect {
        current_cull = current_cull.intersect(rect);
    }
    if capture.clip_to_viewport {
        if let Some(rect) = PaintCullRegion::for_capture(
            LayoutRect::new(
                0.0,
                0.0,
                capture.surface.css_width,
                capture.surface.css_height,
            ),
            PaintPixelGrid::new(capture.surface.device_scale),
        )
        .local_rect(capture.viewport_to_surface)
        {
            current_cull = current_cull.intersect(rect);
        }
        snapshot.push_fragment(PaintFragment::PushClip {
            shape: PaintShape::Rect(capture.viewport_rect),
            transform: capture.viewport_to_surface,
        });
    }
    if let Some(background) = propagated_background {
        let transform = capture.viewport_to_surface;
        let paint_space = PaintSpace::ROOT.with_outer_transform(transform);
        let mut canvas = capture.viewport_rect;
        if capture.print_document {
            // A short final band can start anywhere in the document. Allow
            // another full printable page beyond its end, including when
            // horizontal overflow causes the PDF to shrink the document.
            let width_fit = (canvas.width / projection.viewport.css_width as f32).max(1.0);
            canvas.height += (projection.viewport.css_height as f32 + 1.0) * width_fit;
            canvas.width += 1.0;
        }
        let mut text_clip_mask = |snapshot: &mut PaintSnapshot| {
            project_background_text_clip_mask(
                projection,
                background,
                &[],
                TextClipMaskScope::AllGlyphs,
                current_cull,
                &mut metrics,
                snapshot,
            );
        };
        project_background_layers(
            &projection.world.boxes[background],
            BoxAreas::for_rect(canvas),
            capture.print_document.then_some(capture.viewport_rect),
            paint_space,
            projection.css_images,
            &mut snapshot,
            &mut text_clip_mask,
        );
        if capture.print_document {
            snapshot.print_canvas_end = snapshot.fragments.len();
        }
    }

    let mut context_cull_regions = Vec::new();
    let mut context_layers: Vec<ContextPaintState> = Vec::new();
    let mut saw_plane = false;
    let mut active_clips = ActivePaintClipChain::default();
    // Runs under each scroll container's overflow clip, by box index, and the
    // records of scroll containers that are not stacking contexts.
    let mut chunk_runs: HashMap<usize, Vec<std::ops::Range<usize>>> = HashMap::new();
    let mut chunk_scrollers: Vec<(usize, crate::PaintLayerRecord)> = Vec::new();
    let mut event_index = 0usize;
    let mut inline_text = HashMap::new();
    while event_index < projection.metadata.events.len() {
        let event = projection.metadata.events[event_index];
        if let PaintOrderEvent::PushStackingContext(_) = event {
            // Context boundaries reset per-fragment clips even when the
            // complete balanced range is outside this capture.
            active_clips.clear(&mut snapshot);
            if cull_plan.event_misses(event_index, current_cull)
                && let Some(pop_index) = cull_plan.matching_pop(event_index)
            {
                metrics.culled_event_count = metrics
                    .culled_event_count
                    .saturating_add(pop_index - event_index + 1);
                event_index = pop_index + 1;
                continue;
            }
            context_cull_regions.push(current_cull);
            if cull_plan.disables_descendant_culling(event_index) {
                // Like the reference engine infinite cull rect below a pixel-moving
                // filter/perspective boundary: source pixels outside the
                // capture may still contribute to visible output.
                current_cull = PaintCullRegion::Infinite;
            }
        } else if !matches!(event, PaintOrderEvent::PopStackingContext(_))
            && cull_plan.event_misses(event_index, current_cull)
        {
            metrics.culled_event_count = metrics.culled_event_count.saturating_add(1);
            event_index += 1;
            continue;
        }

        let contents_cull = if let PaintOrderEvent::BoxContents(id) = event
            && projection.world.boxes[id]
                .element_semantics()
                .and_then(|element| element.replaced)
                .is_some_and(|kind| {
                    matches!(kind, LayoutReplacedKind::Frame | LayoutReplacedKind::Svg)
                }) {
            let clipped = clipped_replaced_cull_region(
                projection,
                current_cull,
                projection.metadata.boxes[projection.world.boxes.index_of(id)].content_clip,
                &active_clips.filter_output_clips,
                snapshot.pixel_grid(),
            );
            if cull_plan.event_misses(event_index, clipped) {
                metrics.culled_event_count = metrics.culled_event_count.saturating_add(1);
                event_index += 1;
                continue;
            }
            clipped
        } else {
            current_cull
        };

        match event {
            PaintOrderEvent::BoxOutsetShadow(id) => {
                active_clips.transition_to(
                    projection,
                    projection
                        .geometry(projection.world.boxes.index_of(id))
                        .clip_chain,
                    &mut snapshot,
                );
                project_outset_box_shadows(projection, id, &mut snapshot);
            }
            PaintOrderEvent::PushStackingContext(id) => {
                // `::backdrop` of a top-layer element: one viewport-sized fill
                // right below the element, above the rest of the document.
                if let Some(color) = projection.world.boxes[id].style.backdrop_color()
                    && projection.world.boxes[id].style.in_top_layer()
                {
                    active_clips.transition_to(
                        projection,
                        projection
                            .geometry(projection.world.boxes.index_of(id))
                            .clip_chain,
                        &mut snapshot,
                    );
                    snapshot.push_fragment(PaintFragment::Fill {
                        shape: PaintShape::Rect(capture.viewport_rect),
                        brush: crate::PaintBrush::Solid(color),
                        transform: capture.viewport_to_surface,
                        fill_rule: crate::PaintFillRule::NonZero,
                    });
                }
                let layer_start = snapshot.fragments.len();
                let layout_box = &projection.world.boxes[id];
                let style = &layout_box.style;
                let geometry = projection.geometry(projection.world.boxes.index_of(id));
                let space = &projection.paint_spaces[geometry.coordinate_space.index()];
                let viewport_transform = space.local_transform();
                let paint_space = space.with_outer_transform(capture.viewport_to_surface);
                let transform = paint_space.local_transform();
                let areas = BoxAreas::for_box(projection, id);
                let mut filters = project_filters(style);
                let svg_references = projection.world.css_svg_references.get(&id);
                if let Some(references) = svg_references.filter(|r| r.has_filter_url) {
                    // `url()` entries were resolved by the layout pass. An
                    // unresolved entry disables the whole chain.
                    filters.effects = references
                        .filters
                        .as_deref()
                        .map(<[crate::PaintFilter]>::to_vec)
                        .unwrap_or_default();
                    filters.skipped_url = false;
                }
                let has_filter_group = filters.has_identity_effect || !filters.effects.is_empty();
                let plane = plane3d::plane_for_box(
                    projection,
                    id,
                    capture.viewport_to_surface,
                    cull_plan.context_source_bounds(event_index),
                );
                // Filter source paint may sample outside a CSS clip. Keep the
                // rectangle around the filtered output and omit it from the
                // per-fragment clip chain until this context closes. A 3D
                // plane is warped after painting, so ancestor clips must also
                // apply to its output rather than to its pre-warp content.
                let filter_output_clips = if has_filter_group || plane.is_some() {
                    active_clips.push_filter_output_clips(
                        projection,
                        projection
                            .geometry(projection.world.boxes.index_of(id))
                            .clip_chain,
                        &mut snapshot,
                    )
                } else {
                    0
                };
                let plane_source = plane.as_ref().map(|plane| plane.source);
                let plane_layer = if let Some(plane) = plane {
                    let surface = crate::PaintRect::new(
                        0.0,
                        0.0,
                        snapshot.surface.css_width,
                        snapshot.surface.css_height,
                    );
                    snapshot.push_fragment(PaintFragment::PushLayer {
                        opacity: 1.0,
                        blend_mode: crate::PaintBlendMode::Normal,
                        composite: crate::PaintCompositeMode::SrcOver,
                        clip: PaintShape::Rect(surface),
                        transform: crate::LayoutTransform2D::IDENTITY,
                        filter: Some(crate::PaintFilter::Plane(std::sync::Arc::new(plane))),
                    });
                    true
                } else {
                    false
                };
                let mut even_odd_clip_layer = false;
                let mut url_clip: Option<std::sync::Arc<crate::svg::SvgClip>> = None;
                let clip_path_layer = match project_clip_path(style, areas) {
                    Ok(Some(shape)) if clip_path_is_even_odd_polygon(style) => {
                        // Isolate the content; PopStackingContext keeps only
                        // the pixels inside the even-odd polygon.
                        snapshot.push_fragment(PaintFragment::PushLayer {
                            opacity: 1.0,
                            blend_mode: crate::PaintBlendMode::Normal,
                            composite: crate::PaintCompositeMode::SrcOver,
                            clip: PaintShape::Rect(shape.bounds()),
                            transform,
                            filter: None,
                        });
                        even_odd_clip_layer = true;
                        false
                    }
                    Ok(Some(shape)) => {
                        snapshot.push_fragment(PaintFragment::PushClip { shape, transform });
                        true
                    }
                    Ok(None) => false,
                    Err(ClipPathUnsupported::UrlReference)
                        if svg_references.is_some_and(|r| r.clip.is_some()) =>
                    'clip_arm: {
                        let Some(clip) = svg_references.and_then(|r| r.clip.clone()) else {
                            break 'clip_arm false;
                        };
                        // The clipPath's user space starts at the border box.
                        clip.begin_over(
                            &mut snapshot,
                            transform.concatenate(crate::LayoutTransform2D::translation(
                                areas.border_rect.x,
                                areas.border_rect.y,
                            )),
                        );
                        url_clip = Some(clip);
                        false
                    }
                    // An unresolved reference behaves as if clip-path were
                    // not specified.
                    Err(ClipPathUnsupported::UrlReference)
                        if projection.world.css_svg_references.contains_key(&id) =>
                    {
                        false
                    }
                    Err(reason) => {
                        let (code, capability) = match reason {
                            ClipPathUnsupported::UrlReference => (
                                "clip-path-url-reference-unsupported",
                                "URL-referenced clip paths",
                            ),
                        };
                        push_diagnostic_once(
                            &mut snapshot,
                            code,
                            format!("{} uses unsupported {capability}", layout_box.source_label),
                        );
                        false
                    }
                };
                let mask_plan = inspect_css_mask(style);
                let mask_layer = match mask_plan {
                    CssMaskPlan::None => false,
                    CssMaskPlan::Supported { luminance_fallback } => {
                        // Luminance masks are converted per layer in
                        // `project_css_mask`; nothing to diagnose here.
                        let _ = luminance_fallback;
                        snapshot.push_fragment(PaintFragment::PushLayer {
                            opacity: 1.0,
                            blend_mode: crate::PaintBlendMode::Normal,
                            composite: crate::PaintCompositeMode::SrcOver,
                            clip: paint_space.pixel_snapped_box_clip(
                                areas.shape(BoxModelBox::Border),
                                snapshot.pixel_grid(),
                            ),
                            transform: paint_space.property_transform(),
                            filter: None,
                        });
                        true
                    }
                    CssMaskPlan::ResourceDeferred => {
                        push_diagnostic_once(
                            &mut snapshot,
                            "mask-image-type-unsupported",
                            format!(
                                "{} uses an unsupported computed mask image type",
                                layout_box.source_label
                            ),
                        );
                        false
                    }
                };
                if filters.skipped_url {
                    push_diagnostic_once(
                        &mut snapshot,
                        "filter-url-reference-unsupported",
                        format!(
                            "{} uses a URL-referenced filter that software paint cannot resolve",
                            layout_box.source_label
                        ),
                    );
                }
                if filters.has_backdrop_filter {
                    push_diagnostic_once(
                        &mut snapshot,
                        "backdrop-filter-unsupported",
                        format!(
                            "{} uses backdrop-filter, which the CPU backend does not implement",
                            layout_box.source_label
                        ),
                    );
                }
                // A stacking-context effect applies to every pixel produced by
                // the context, including visible descendant overflow, outset
                // shadows, and outlines. the reference engine currently clips this layer to
                // the root border box; that loses valid ink. Map the current
                // raster viewport back into this context instead. The raster
                // target remains the natural resource bound, while filter
                // expansion keeps off-edge source pixels available.
                let effect_source_clip = if let Some(source) = plane_source {
                    // A plane needs its whole pre-warp content, which may lie
                    // outside the viewport before the warp.
                    transform
                        .inverse()
                        .map_or(areas.border_rect, |inverse| {
                            inverse.map_rect(source).bounding_rect()
                        })
                } else {
                    viewport_transform
                        .inverse()
                        .map_or(areas.border_rect, |inverse| {
                            inverse.map_rect(capture.viewport_rect).bounding_rect()
                        })
                };
                let effect_clip = expanded_filter_clip(effect_source_clip, &filters.effects);
                let mut effect_layers = 0usize;
                // An identity-only filter list still isolates its descendants
                // from the backdrop, including their mix-blend-mode effects.
                let needs_effect_layer = style.opacity() < 1.0
                    || style.blend_mode() != crate::PaintBlendMode::Normal
                    || (filters.has_identity_effect && filters.effects.is_empty());
                let mut opacity_fragment = None;
                if needs_effect_layer {
                    if style.opacity() < 1.0
                        && style.blend_mode() == crate::PaintBlendMode::Normal
                        && !filters.has_identity_effect
                    {
                        opacity_fragment = Some(snapshot.fragments.len());
                    }
                    snapshot.push_fragment(PaintFragment::PushLayer {
                        opacity: style.opacity(),
                        blend_mode: style.blend_mode(),
                        composite: crate::PaintCompositeMode::SrcOver,
                        clip: PaintShape::Rect(effect_clip),
                        transform,
                        filter: None,
                    });
                    effect_layers += 1;
                }
                // CSS applies filter functions in list order. Nest the list in
                // reverse so pop order evaluates f1, f2, ... while every CPU
                // layer contains one backend-supported filter node.
                for filter in filters.effects.iter().rev() {
                    snapshot.push_fragment(PaintFragment::PushLayer {
                        opacity: 1.0,
                        blend_mode: crate::PaintBlendMode::Normal,
                        composite: crate::PaintCompositeMode::SrcOver,
                        clip: PaintShape::Rect(effect_clip),
                        transform,
                        filter: Some(filter.clone()),
                    });
                    effect_layers += 1;
                }
                saw_plane |= plane_layer;
                let blocked = context_layers.iter().any(|context| context.blocks_layers)
                    || !active_clips.filter_output_clips.is_empty();
                let layer = (id != projection.world.root && !blocked && !plane_layer)
                    .then(|| {
                        let own_transform = projection.resolved_transform(id);
                        let kind = layer_kind(projection, id, own_transform)?;
                        let key = paint_layer_key(&layout_box.source()?);
                        let border_box = transform.map_rect(areas.border_rect).bounding_rect();
                        let bounds = cull_plan
                            .context_source_bounds(event_index)
                            .map(|rect| {
                                capture.viewport_to_surface.map_rect(rect).bounding_rect()
                            })
                            .unwrap_or(border_box);
                        let pre_transform = own_transform
                            .inverse()
                            .map(|inverse| paint_space.property_transform().concatenate(inverse))?;
                        let sticky = (kind == crate::PaintLayerKind::Sticky)
                            .then(|| sticky_record(projection, id, capture.viewport_to_surface))
                            .flatten();
                        let scroll = (kind == crate::PaintLayerKind::Scroller)
                            .then(|| scroll_record(projection, id, paint_space, &snapshot));
                        Some(PendingLayer {
                            record: crate::PaintLayerRecord {
                                key,
                                kind,
                                fragments: layer_start..layer_start,
                                opacity_fragment,
                                opacity: style.opacity(),
                                bounds,
                                border_box,
                                pre_transform,
                                own_transform,
                                size: crate::PaintSize::new(
                                    areas.border_rect.width,
                                    areas.border_rect.height,
                                ),
                                sticky,
                                scroll,
                                chunks: Vec::new(),
                                origin: layer_start,
                            },
                        })
                    })
                    .flatten();
                // Effects other than the box's own opacity (filters, masks,
                // clip paths, isolation) apply to descendants only through
                // this context's pixels: descendants then stay in it.
                let own_opacity_only = layer.is_some()
                    && effect_layers == usize::from(opacity_fragment.is_some());
                let blocks_layers = plane_layer
                    || mask_layer
                    || clip_path_layer
                    || even_odd_clip_layer
                    || url_clip.is_some()
                    || filter_output_clips > 0
                    || (effect_layers > 0 && !own_opacity_only);
                context_layers.push(ContextPaintState {
                    effect_layers,
                    filter_output_clips,
                    mask_layer,
                    clip_path_layer,
                    even_odd_clip_layer,
                    url_clip,
                    plane_layer,
                    layer,
                    blocks_layers,
                });
            }
            PaintOrderEvent::BoxBackground(id) => {
                let index = projection.world.boxes.index_of(id);
                if id != projection.world.root
                    && projection.scroll_extent(index).is_scroll_container
                    && let Some(source) = projection.world.boxes[id].source()
                {
                    let space = projection.paint_spaces
                        [projection.geometry(index).coordinate_space.index()]
                    .with_outer_transform(capture.viewport_to_surface);
                    let port = projection.scroll_extent(index).scrollport;
                    snapshot.scrollers.push(crate::PaintScrollerRecord {
                        key: paint_layer_key(&source),
                        rect: space.local_transform().map_rect(port).bounding_rect(),
                    });
                    let blocked = context_layers.iter().any(|context| context.blocks_layers)
                        || !active_clips.filter_output_clips.is_empty()
                        || saw_plane;
                    let stacking = projection.world.boxes[id].creates_stacking_context(
                        false,
                        projection.world.boxes[id].parent.is_some_and(|parent| {
                            let display = projection.world.boxes[parent].style.display();
                            display.is_flex_container() || display.is_grid_container()
                        }),
                    );
                    if !blocked && !stacking {
                        // Not a stacking context: its descendants paint in
                        // several phases, each under its overflow clip.
                        let areas = BoxAreas::for_box(projection, id);
                        let border_box = space.local_transform().map_rect(areas.border_rect).bounding_rect();
                        chunk_scrollers.push((
                            index,
                            crate::PaintLayerRecord {
                                key: paint_layer_key(&source),
                                kind: crate::PaintLayerKind::Scroller,
                                fragments: 0..0,
                                opacity_fragment: None,
                                opacity: 1.0,
                                bounds: border_box,
                                border_box,
                                pre_transform: space.property_transform(),
                                own_transform: crate::LayoutTransform2D::IDENTITY,
                                size: crate::PaintSize::new(areas.border_rect.width, areas.border_rect.height),
                                sticky: None,
                                scroll: Some(scroll_record(projection, id, space, &snapshot)),
                                chunks: Vec::new(),
                                origin: snapshot.fragments.len(),
                            },
                        ));
                    }
                }
                active_clips.transition_to(
                    projection,
                    projection.geometry(index).clip_chain,
                    &mut snapshot,
                );
                if let Some(links) = &links
                    && let Some(fragment) = projection.metadata.boxes[index].direct_fragment
                {
                    links.append(projection, fragment, &mut snapshot);
                }
                project_box_background(
                    projection,
                    id,
                    &active_clips.filter_output_clips,
                    propagated_background,
                    capture.include_backgrounds,
                    current_cull,
                    &mut metrics,
                    &mut snapshot,
                );
            }
            PaintOrderEvent::BoxContents(id) => {
                active_clips.transition_to(
                    projection,
                    projection.metadata.boxes[projection.world.boxes.index_of(id)].content_clip,
                    &mut snapshot,
                );
                if let Some(links) = &links {
                    for fragment in projection.inline_fragments(id) {
                        if matches!(fragment.kind, crate::LayoutFragmentKind::Text { .. }) {
                            links.append(projection, fragment.id, &mut snapshot);
                        }
                    }
                }
                project_box_contents(
                    projection,
                    id,
                    contents_cull,
                    paint_frame,
                    capture.include_backgrounds && propagated_background != Some(id),
                    &mut snapshot,
                )?;
            }
            PaintOrderEvent::InlineContents(id) => {
                active_clips.transition_to(
                    projection,
                    projection.metadata.boxes[projection.world.boxes.index_of(id)].content_clip,
                    &mut snapshot,
                );
                if let Some(links) = &links {
                    for fragment in projection.inline_fragments(id) {
                        if matches!(fragment.kind, crate::LayoutFragmentKind::InlineBox { .. }) {
                            links.append(projection, fragment.id, &mut snapshot);
                        }
                    }
                }
                project_inline_contents(
                    projection,
                    id,
                    &active_clips.filter_output_clips,
                    None,
                    capture.include_backgrounds,
                    current_cull,
                    &mut metrics,
                    &inline_images,
                    &mut snapshot,
                );
            }
            PaintOrderEvent::BoxText(id) => {
                active_clips.transition_to(
                    projection,
                    projection.metadata.boxes[projection.world.boxes.index_of(id)].content_clip,
                    &mut snapshot,
                );
                project_box_text(projection, id, current_cull, &mut metrics, &mut snapshot);
            }
            PaintOrderEvent::BoxCaret(id) | PaintOrderEvent::InlineSelection { owner: id, .. } => {
                active_clips.transition_to(
                    projection,
                    projection.metadata.boxes[projection.world.boxes.index_of(id)].content_clip,
                    &mut snapshot,
                );
                let space = &projection.paint_spaces[projection.world.boxes.index_of(id) + 1];
                let range = match event {
                    PaintOrderEvent::InlineSelection { start, end, .. } => Some(start..end),
                    _ => None,
                };
                project_selection(
                    &projection.world.boxes[id],
                    space
                        .with_outer_transform(snapshot.viewport_to_surface)
                        .local_transform(),
                    current_cull.local_rect(space.local_transform()),
                    &mut snapshot,
                    range.as_ref(),
                );
            }
            PaintOrderEvent::InlineBox { owner, fragment } => {
                active_clips.transition_to(
                    projection,
                    projection.metadata.boxes[projection.world.boxes.index_of(owner)].content_clip,
                    &mut snapshot,
                );
                if let Some(links) = &links {
                    links.append(
                        projection,
                        projection.inline_fragments(owner)[fragment].id,
                        &mut snapshot,
                    );
                }
                project_inline_contents(
                    projection,
                    owner,
                    &active_clips.filter_output_clips,
                    Some(fragment),
                    capture.include_backgrounds,
                    current_cull,
                    &mut metrics,
                    &inline_images,
                    &mut snapshot,
                );
            }
            PaintOrderEvent::InlineText { owner, line, item } => {
                let layout_box = &projection.world.boxes[owner];
                if !layout_box.style.is_visible() {
                    event_index += 1;
                    continue;
                }
                active_clips.transition_to(
                    projection,
                    projection.metadata.boxes[projection.world.boxes.index_of(owner)].content_clip,
                    &mut snapshot,
                );
                let space = projection.paint_spaces[projection.world.boxes.index_of(owner) + 1]
                    .with_outer_transform(snapshot.viewport_to_surface);
                let viewport_transform = projection.paint_spaces
                    [projection.world.boxes.index_of(owner) + 1]
                    .local_transform();
                let Some(inline_context) = layout_box.inline_layout.as_ref() else {
                    event_index += 1;
                    continue;
                };
                let text = inline_text.entry(owner).or_insert_with(|| {
                    InlineTextPaint::new(inline_context, snapshot.retain_text_semantics)
                });
                text.project_run(
                    layout_box,
                    line,
                    item,
                    space.local_transform(),
                    current_cull.local_rect(viewport_transform),
                    &mut metrics,
                    &mut snapshot,
                );
            }
            PaintOrderEvent::TableCollapsedBorders(id) => {
                active_clips.transition_to(
                    projection,
                    projection
                        .geometry(projection.world.boxes.index_of(id))
                        .clip_chain,
                    &mut snapshot,
                );
                project_collapsed_table_borders(projection, id, &mut snapshot);
            }
            PaintOrderEvent::Scrollbar(id) => {
                let index = projection.world.boxes.index_of(id);
                let geometry = projection.geometry(index);
                let is_root = id == projection.world.root;
                if (!is_root || capture.paint_root_scrollbars)
                    && let Some(controls) = projection.scrollbar_controls(index)
                    && projection.world.boxes[index].style.is_visible()
                {
                    active_clips.transition_to(projection, controls.clip_chain, &mut snapshot);
                    let space = if is_root {
                        PaintSpace::ROOT
                    } else {
                        projection.paint_spaces[geometry.coordinate_space.index()]
                    };
                    project_scrollbars(
                        controls,
                        space.with_outer_transform(snapshot.viewport_to_surface),
                        &mut snapshot,
                    );
                }
            }
            PaintOrderEvent::BoxOutline(id) | PaintOrderEvent::EndBoxGroup(id) => {
                let geometry = projection.geometry(projection.world.boxes.index_of(id));
                active_clips.transition_to(projection, geometry.clip_chain, &mut snapshot);
                project_box_outline(projection, id, &mut snapshot);
            }
            PaintOrderEvent::PopStackingContext(id) => {
                active_clips.clear(&mut snapshot);
                let Some(state) = context_layers.pop() else {
                    event_index += 1;
                    continue;
                };
                for _ in 0..state.effect_layers {
                    snapshot.push_fragment(PaintFragment::PopLayer);
                }
                if state.mask_layer {
                    let layout_box = &projection.world.boxes[id];
                    let geometry = projection.geometry(projection.world.boxes.index_of(id));
                    let paint_space = projection.paint_spaces[geometry.coordinate_space.index()]
                        .with_outer_transform(capture.viewport_to_surface);
                    let areas = BoxAreas::for_box(projection, id);
                    snapshot.push_fragment(PaintFragment::PushLayer {
                        opacity: 1.0,
                        blend_mode: crate::PaintBlendMode::Normal,
                        composite: crate::PaintCompositeMode::DestIn,
                        clip: paint_space.pixel_snapped_box_clip(
                            areas.shape(BoxModelBox::Border),
                            snapshot.pixel_grid(),
                        ),
                        transform: paint_space.property_transform(),
                        filter: None,
                    });
                    let native_mask = layout_box.element_semantics().is_some_and(|semantics| {
                        semantics.replaced == Some(crate::LayoutReplacedKind::Svg)
                    }) && projection.replaced_image(id).is_some_and(|resource| {
                        let LayoutImageContent::SvgScene(scene) = &resource.content else {
                            return false;
                        };
                        let destination = paint_space.pre_transform_rect(areas.content_rect);
                        let transform = paint_space.property_transform().concatenate(
                            crate::LayoutTransform2D::translation(destination.x, destination.y),
                        );
                        scene.paint_root_mask(&mut snapshot, transform)
                    });
                    if !native_mask {
                        project_css_mask(
                            layout_box,
                            areas,
                            paint_space,
                            projection.css_images,
                            &mut snapshot,
                        );
                    }
                    snapshot.push_fragment(PaintFragment::PopLayer); // DestIn mask
                    snapshot.push_fragment(PaintFragment::PopLayer); // isolation
                }
                if state.clip_path_layer {
                    snapshot.push_fragment(PaintFragment::PopLayer);
                }
                if let Some(clip) = &state.url_clip {
                    let geometry = projection.geometry(projection.world.boxes.index_of(id));
                    let transform = projection.paint_spaces[geometry.coordinate_space.index()]
                        .with_outer_transform(capture.viewport_to_surface)
                        .local_transform();
                    let border = BoxAreas::for_box(projection, id).border_rect;
                    clip.end_over(
                        &mut snapshot,
                        transform.concatenate(crate::LayoutTransform2D::translation(
                            border.x, border.y,
                        )),
                    );
                }
                if state.even_odd_clip_layer {
                    let layout_box = &projection.world.boxes[id];
                    let geometry = projection.geometry(projection.world.boxes.index_of(id));
                    let paint_space = projection.paint_spaces[geometry.coordinate_space.index()]
                        .with_outer_transform(capture.viewport_to_surface);
                    let transform = paint_space.local_transform();
                    let areas = BoxAreas::for_box(projection, id);
                    if let Ok(Some(shape)) = project_clip_path(&layout_box.style, areas) {
                        snapshot.push_fragment(PaintFragment::PushLayer {
                            opacity: 1.0,
                            blend_mode: crate::PaintBlendMode::Normal,
                            composite: crate::PaintCompositeMode::DestIn,
                            clip: PaintShape::Rect(shape.bounds()),
                            transform,
                            filter: None,
                        });
                        snapshot.push_fragment(PaintFragment::Fill {
                            shape,
                            brush: crate::PaintBrush::Solid(crate::PaintColor::new(
                                0.0, 0.0, 0.0, 1.0,
                            )),
                            transform,
                            fill_rule: crate::PaintFillRule::EvenOdd,
                        });
                        snapshot.push_fragment(PaintFragment::PopLayer);
                    }
                    snapshot.push_fragment(PaintFragment::PopLayer);
                }
                if state.plane_layer {
                    snapshot.push_fragment(PaintFragment::PopLayer);
                }
                active_clips.pop_filter_output_clips(state.filter_output_clips, &mut snapshot);
                active_clips.drain_runs(&mut chunk_runs);
                if let Some(mut pending) = state.layer {
                    pending.record.fragments.end = snapshot.fragments.len();
                    if pending.record.kind == crate::PaintLayerKind::Scroller {
                        pending.record.chunks = chunk_runs
                            .remove(&projection.world.boxes.index_of(id))
                            .unwrap_or_default();
                    }
                    if !pending.record.fragments.is_empty() {
                        snapshot.layers.push(pending.record);
                    }
                }
                debug_assert!(projection.world.boxes[id].creates_stacking_context(
                    id == projection.world.root,
                    projection.world.boxes[id].parent.is_some_and(|parent| {
                        let display = projection.world.boxes[parent].style.display();
                        display.is_flex_container() || display.is_grid_container()
                    })
                ));
                if let Some(region) = context_cull_regions.pop() {
                    current_cull = region;
                }
            }
        }
        event_index += 1;
    }
    active_clips.clear(&mut snapshot);
    active_clips.drain_runs(&mut chunk_runs);
    for (index, mut record) in chunk_scrollers {
        let Some(chunks) = chunk_runs.remove(&index) else { continue };
        let (Some(first), Some(last)) = (
            chunks.iter().map(|chunk| chunk.start).min(),
            chunks.iter().map(|chunk| chunk.end).max(),
        ) else {
            continue;
        };
        record.fragments = first..last;
        record.chunks = chunks;
        snapshot.layers.push(record);
    }
    debug_assert!(active_clips.filter_output_clips.is_empty());
    debug_assert!(context_layers.is_empty());
    debug_assert!(context_cull_regions.is_empty());
    if capture.clip_to_viewport {
        snapshot.push_fragment(PaintFragment::PopLayer);
    }
    // Depth-sort preserve-3d contexts now that every plane is in the stream.
    // Sorting moves fragments, so layer ranges would no longer hold.
    if saw_plane {
        snapshot.layers.clear();
    }
    snapshot.root_scroll = root_scroll_record(projection, &snapshot, capture.viewport_to_surface);
    snapshot.snaps = snap_records(projection);
    let fragment_count = snapshot.fragments.len();
    snapshot.fragments = plane3d::sort_3d_contexts(std::mem::take(&mut snapshot.fragments));
    if snapshot.fragments.len() != fragment_count {
        // Reordering moves fragments; keep print-link anchors in range.
        let len = snapshot.fragments.len();
        for link in &mut snapshot.links {
            if link.before_fragment != usize::MAX {
                link.before_fragment = link.before_fragment.min(len);
            }
        }
    }
    Ok(PaintProjectionResult { snapshot, metrics })
}

fn clipped_replaced_cull_region<N: Copy + Debug + Eq + Hash>(
    projection: &PaintProjection<'_, N>,
    mut region: PaintCullRegion,
    mut clip: Option<LayoutClipChainId>,
    filter_output_clips: &[LayoutOutputBoxId],
    grid: PaintPixelGrid,
) -> PaintCullRegion {
    // A pixel-moving filter takes its source beyond the capture bounds.
    if region == PaintCullRegion::Infinite {
        return region;
    }
    while let Some(id) = clip {
        let node = &projection.clip_chain[id.index()];
        match node.kind {
            LayoutClipKind::Viewport => {}
            LayoutClipKind::CssRect(owner) if filter_output_clips.contains(&owner) => {}
            _ => {
                let space = projection.paint_spaces[node.coordinate_space.index()];
                // Match the coordinates used by push_clip_node, including
                // snapping the overflow edge before the CSS transform.
                let (rect, transform) = if matches!(node.kind, LayoutClipKind::Overflow(_)) {
                    let Some(rect) = space.pixel_snapped_rect(node.rect, grid) else {
                        return PaintCullRegion::Empty;
                    };
                    (rect, space.property_transform())
                } else {
                    (node.rect, space.local_transform())
                };
                region = cull::clip_cull_region(region, transform, rect, grid);
            }
        }
        clip = node.parent;
    }
    region
}

fn paint_clip_chain<N>(
    projection: &PaintProjection<'_, N>,
    clip: Option<LayoutClipChainId>,
    filter_output_clips: &[LayoutOutputBoxId],
) -> Vec<LayoutClipChainId>
where
    N: Copy + Debug + Eq + Hash,
{
    let mut chain = Vec::new();
    let mut current = clip;
    while let Some(id) = current {
        let node = &projection.clip_chain[id.index()];
        // The viewport and any hoisted CSS clips already wrap this paint.
        let needed = match node.kind {
            LayoutClipKind::Viewport => false,
            LayoutClipKind::CssRect(owner) => !filter_output_clips.contains(&owner),
            LayoutClipKind::Overflow(_) => true,
        };
        if needed {
            chain.push(id);
        }
        current = node.parent;
    }
    chain.reverse();
    chain
}

fn push_clip_node<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutClipChainId,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    let node = &projection.clip_chain[id.index()];
    let paint_space = projection.paint_spaces[node.coordinate_space.index()]
        .with_outer_transform(snapshot.viewport_to_surface);
    let overflow_owner = match node.kind {
        LayoutClipKind::Overflow(owner) => Some(owner),
        _ => None,
    };
    let shape = overflow_owner.map_or(PaintShape::Rect(node.rect), |owner| {
        let layout_box = &projection.world.boxes[owner.index()];
        let border_radii = layout_box.style.border_radii(
            layout_box.final_layout.size.width,
            layout_box.final_layout.size.height,
        );
        canonical_shape(
            node.rect,
            inset_radii(
                border_radii,
                PaintEdgeSizes::new(
                    layout_box.final_layout.border.top,
                    layout_box.final_layout.border.right,
                    layout_box.final_layout.border.bottom,
                    layout_box.final_layout.border.left,
                ),
            ),
        )
    });
    // Overflow edges share the box's snapped paint geometry. Fractional clips
    // otherwise blend an edge differently when atomic paint ordering keeps a
    // background and its text in one clip layer instead of reopening it.
    let (shape, transform) = if overflow_owner.is_some() {
        (
            paint_space.pixel_snapped_box_clip(shape, snapshot.pixel_grid()),
            paint_space.property_transform(),
        )
    } else {
        (shape, paint_space.local_transform())
    };
    snapshot.push_fragment(PaintFragment::PushClip { shape, transform });
}

fn push_clip_chain<N>(
    projection: &PaintProjection<'_, N>,
    clip: Option<LayoutClipChainId>,
    filter_output_clips: &[LayoutOutputBoxId],
    snapshot: &mut PaintSnapshot,
) -> usize
where
    N: Copy + Debug + Eq + Hash,
{
    let chain = paint_clip_chain(projection, clip, filter_output_clips);
    for id in &chain {
        push_clip_node(projection, *id, snapshot);
    }
    chain.len()
}

fn pop_clips(count: usize, snapshot: &mut PaintSnapshot) {
    for _ in 0..count {
        snapshot.push_fragment(PaintFragment::PopLayer);
    }
}

fn canvas_background<N>(
    world: &LayoutWorld<N>,
    root: LayoutBoxId,
    base_background_color: PaintColor,
) -> (PaintColor, Option<LayoutBoxId>)
where
    N: Copy + Debug + Eq + Hash,
{
    let root_box = &world.boxes[root];
    let is_html_root = root_box
        .element_semantics()
        .is_some_and(|element| element.is_html_element("html"));
    if !is_html_root {
        return (base_background_color, None);
    }
    if style_has_canvas_background(&root_box.style) {
        return (
            composite_canvas_background(root_box.style.background_color(), base_background_color),
            Some(root),
        );
    }

    let mut stack = root_box.children.iter().rev().copied().collect::<Vec<_>>();
    while let Some(id) = stack.pop() {
        let layout_box = &world.boxes[id];
        if layout_box
            .element_semantics()
            .is_some_and(|element| element.is_html_element("body"))
        {
            if style_has_canvas_background(&layout_box.style) {
                return (
                    composite_canvas_background(
                        layout_box.style.background_color(),
                        base_background_color,
                    ),
                    Some(id),
                );
            }
            break;
        }
        stack.extend(layout_box.children.iter().rev().copied());
    }
    (base_background_color, None)
}

fn composite_canvas_background(color: PaintColor, base: PaintColor) -> PaintColor {
    let base_alpha = base.alpha * (1.0 - color.alpha);
    let alpha = color.alpha + base_alpha;
    if alpha == 0.0 {
        return PaintColor::TRANSPARENT;
    }
    let component =
        |foreground, background| (foreground * color.alpha + background * base_alpha) / alpha;
    PaintColor::new(
        component(color.red, base.red),
        component(color.green, base.green),
        component(color.blue, base.blue),
        alpha,
    )
}

fn style_has_canvas_background(style: &crate::ResolvedLayoutStyle) -> bool {
    if style.background_color().alpha > 0.0 {
        return true;
    }
    style.aries_style_computed_values().is_some_and(|computed| {
        computed
            .get_background()
            .background_image
            .0
            .iter()
            .any(|image| !matches!(image, GenericImage::None))
    })
}

fn project_box_background<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    filter_output_clips: &[LayoutOutputBoxId],
    propagated_background: Option<LayoutBoxId>,
    include_backgrounds: bool,
    cull: PaintCullRegion,
    metrics: &mut PaintProjectionMetrics,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    if layout_box.inline_flattened || !layout_box.style.is_visible() {
        return;
    }
    let geometry = projection.geometry(projection.world.boxes.index_of(id));
    let paint_space = projection.paint_spaces[geometry.coordinate_space.index()]
        .with_outer_transform(snapshot.viewport_to_surface);
    let areas = BoxAreas::for_box(projection, id);
    let rect = areas.border_rect;
    let radii = areas.border_radii;

    let shadows = layout_box.style.box_shadows(
        paint_space.pre_transform_rect(rect),
        radii,
        paint_space.property_transform(),
    );

    if include_backgrounds && propagated_background != Some(id) {
        let mut color = layout_box.style.background_color();
        match unavailable_replaced_content_paint(projection, id) {
            Some(UnavailableReplacedContentPaint::OpaquePlaceholder) => {
                report_replaced_placeholder(&layout_box.source_label, snapshot);
                if color.alpha <= 0.0 {
                    color = PaintColor::new(0.82, 0.84, 0.87, 1.0);
                }
            }
            Some(UnavailableReplacedContentPaint::TransparentCanvas) => {
                snapshot.push_diagnostic(PaintDiagnostic::new(
                    "canvas-content-unavailable",
                    format!(
                        "{} uses a transparent fallback because the canvas backing store is not connected to paint",
                        layout_box.source_label
                    ),
                    PaintDiagnosticSeverity::Warning,
                ));
            }
            None => {}
        }
        let mut text_clip_mask = |snapshot: &mut PaintSnapshot| {
            project_background_text_clip_mask(
                projection,
                id,
                filter_output_clips,
                TextClipMaskScope::AllGlyphs,
                cull,
                metrics,
                snapshot,
            );
        };
        project_background_color(
            layout_box,
            areas,
            paint_space,
            color,
            snapshot,
            &mut text_clip_mask,
        );
        project_background_layers(
            layout_box,
            areas,
            None,
            paint_space,
            projection.css_images,
            snapshot,
            &mut text_clip_mask,
        );
    }

    let layout = layout_box.final_layout;
    let widths = PaintEdgeSizes::new(
        layout.border.top,
        layout.border.right,
        layout.border.bottom,
        layout.border.left,
    );
    for shadow in shadows.iter().filter(|shadow| shadow.inset).rev() {
        snapshot.push_fragment(PaintFragment::BoxShadow(shadow.clone()));
    }
    if !layout_box.collapsed_table_border_part {
        let border_image =
            border_image_area(&layout_box.style, rect, widths).map(|area| BorderImageGeometry {
                area,
                widths,
                fragment_clip: None,
            });
        project_box_border(
            layout_box,
            rect,
            widths,
            radii,
            border_image,
            paint_space,
            projection.css_images,
            || {
                cull.local_rect(
                    projection.paint_spaces[geometry.coordinate_space.index()].local_transform(),
                )
            },
            snapshot,
        );
    }
}

/// Replays only descendant text ink for a `background-clip:text` mask.
///
/// This mirrors the reference engine `PaintPhase::kTextClip` traversal without retaining a
/// second layout tree: each box reuses its pass-owned Parley output and exact
/// coordinate space, while ordinary foreground paint remains in paint order.
fn project_background_text_clip_mask<N>(
    projection: &PaintProjection<'_, N>,
    root: LayoutBoxId,
    filter_output_clips: &[LayoutOutputBoxId],
    scope: TextClipMaskScope,
    cull: PaintCullRegion,
    metrics: &mut PaintProjectionMetrics,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    project_box_text_clip_mask(
        projection,
        root,
        filter_output_clips,
        scope,
        cull,
        metrics,
        snapshot,
    );

    // A block/background root owns every descendant IFC. A flattened inline
    // instead selects its runs from the shared root IFC, then includes only
    // independent IFCs rooted inside that inline's box subtree.
    let mut stack: Vec<LayoutBoxId> = match scope {
        TextClipMaskScope::AllGlyphs => projection.world.boxes[root]
            .children
            .iter()
            .rev()
            .copied()
            .collect(),
        TextClipMaskScope::InlineBox(target) => projection.world.boxes[target]
            .children
            .iter()
            .rev()
            .copied()
            .collect(),
    };
    while let Some(id) = stack.pop() {
        let layout_box = &projection.world.boxes[id];
        stack.extend(layout_box.children.iter().rev().copied());
        project_box_text_clip_mask(
            projection,
            id,
            filter_output_clips,
            TextClipMaskScope::AllGlyphs,
            cull,
            metrics,
            snapshot,
        );
    }
}

fn project_box_text_clip_mask<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    filter_output_clips: &[LayoutOutputBoxId],
    scope: TextClipMaskScope,
    cull: PaintCullRegion,
    metrics: &mut PaintProjectionMetrics,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    if !layout_box.style.is_visible() {
        return;
    }
    let geometry = projection.geometry(projection.world.boxes.index_of(id));
    let viewport_transform =
        projection.paint_spaces[geometry.coordinate_space.index()].local_transform();
    let local_cull = cull.local_rect(viewport_transform);
    let transform = snapshot.viewport_to_surface.concatenate(viewport_transform);
    let clip_count = push_clip_chain(
        projection,
        projection.metadata.boxes[projection.world.boxes.index_of(id)].content_clip,
        filter_output_clips,
        snapshot,
    );
    project_text_clip_mask(layout_box, transform, local_cull, metrics, snapshot, scope);
    pop_clips(clip_count, snapshot);
}

fn project_outset_box_shadows<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    if layout_box.inline_flattened || !layout_box.style.is_visible() {
        return;
    }
    let geometry = projection.geometry(projection.world.boxes.index_of(id));
    let paint_space = projection.paint_spaces[geometry.coordinate_space.index()]
        .with_outer_transform(snapshot.viewport_to_surface);
    let areas = BoxAreas::for_box(projection, id);
    for shadow in layout_box
        .style
        .box_shadows(
            paint_space.pre_transform_rect(areas.border_rect),
            areas.border_radii,
            paint_space.property_transform(),
        )
        .into_iter()
        .filter(|shadow| !shadow.inset)
        .rev()
    {
        snapshot.push_fragment(PaintFragment::BoxShadow(shadow));
    }
}

fn push_diagnostic_once(snapshot: &mut PaintSnapshot, code: &'static str, message: String) {
    if snapshot.diagnostics.iter().any(|item| item.code == code) {
        return;
    }
    snapshot.push_diagnostic(PaintDiagnostic::new(
        code,
        message,
        PaintDiagnosticSeverity::Warning,
    ));
}

fn project_box_outline<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    if layout_box.inline_flattened || !layout_box.style.is_visible() {
        return;
    }
    let geometry = projection.geometry(projection.world.boxes.index_of(id));
    let paint_space = projection.paint_spaces[geometry.coordinate_space.index()]
        .with_outer_transform(snapshot.viewport_to_surface);
    let radii = layout_box
        .style
        .border_radii(geometry.border_box.width, geometry.border_box.height);
    if let Some(outline) = layout_box.style.outline_fragment(
        paint_space.pre_transform_rect(geometry.border_box),
        radii,
        paint_space.property_transform(),
    ) {
        snapshot.push_fragment(outline);
    }
}

fn project_box_contents<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    cull: PaintCullRegion,
    paint_frame: &mut dyn FnMut(
        LayoutBoxId,
        Option<crate::LayoutRect>,
    ) -> Result<Option<PaintSnapshot>, LayoutError>,
    include_placeholder: bool,
    snapshot: &mut PaintSnapshot,
) -> Result<(), LayoutError>
where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    if !layout_box.style.is_visible() {
        return Ok(());
    }
    let geometry = projection.geometry(projection.world.boxes.index_of(id));
    let viewport_space = projection.paint_spaces[geometry.coordinate_space.index()];
    let paint_space = viewport_space.with_outer_transform(snapshot.viewport_to_surface);
    let transform = paint_space.local_transform();
    if layout_box
        .element_semantics()
        .and_then(|element| element.replaced)
        == Some(LayoutReplacedKind::Frame)
    {
        let Some(content) = viewport_space.pixel_snapped_rect(
            BoxAreas::for_box(projection, id).content_rect,
            snapshot.pixel_grid(),
        ) else {
            return Ok(());
        };
        let origin = crate::LayoutTransform2D::translation(content.x, content.y);
        let local_to_viewport = viewport_space.property_transform().concatenate(origin);
        if let Some(child) = paint_frame(id, cull.local_rect(local_to_viewport))? {
            snapshot.append_embedded_snapshot(
                child,
                crate::PaintRect::new(0.0, 0.0, content.width, content.height),
                snapshot.viewport_to_surface.concatenate(local_to_viewport),
            );
        } else if include_placeholder {
            project_replaced_placeholder(projection, id, paint_space, snapshot);
        }
    } else {
        project_replaced_image(projection, id, paint_space, include_placeholder, snapshot);
    }
    project_form_control_appearance(layout_box, geometry.border_box, transform, snapshot);
    Ok(())
}

fn report_replaced_placeholder(label: &str, snapshot: &mut PaintSnapshot) {
    snapshot.push_diagnostic(PaintDiagnostic::new(
        "replaced-content-placeholder",
        format!(
            "{label} uses deterministic placeholder paint because replaced content is unavailable"
        ),
        PaintDiagnosticSeverity::Warning,
    ));
}

fn project_replaced_placeholder<N: Copy + Debug + Eq + Hash>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    paint_space: PaintSpace,
    snapshot: &mut PaintSnapshot,
) {
    let layout_box = &projection.world.boxes[id];
    report_replaced_placeholder(&layout_box.source_label, snapshot);
    if !style_has_canvas_background(&layout_box.style)
        && let Some(shape) = paint_space.pixel_snapped_box_shape(
            BoxAreas::for_box(projection, id).shape(BoxModelBox::Content),
            snapshot.pixel_grid(),
        )
    {
        snapshot.push_fragment(PaintFragment::Fill {
            fill_rule: crate::PaintFillRule::NonZero,
            shape,
            brush: crate::PaintBrush::Solid(PaintColor::new(0.82, 0.84, 0.87, 1.0)),
            transform: paint_space.property_transform(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn project_inline_contents<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    filter_output_clips: &[LayoutOutputBoxId],
    selected_fragment: Option<usize>,
    include_backgrounds: bool,
    cull: PaintCullRegion,
    metrics: &mut PaintProjectionMetrics,
    inline_images: &InlineBorderImages,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    if !layout_box.style.is_visible() {
        return;
    }
    let space = &projection.paint_spaces[projection.world.boxes.index_of(id) + 1];
    let local_cull = cull.local_rect(space.local_transform());
    let paint_space = space.with_outer_transform(snapshot.viewport_to_surface);
    let mut text_clip_mask = |scope: TextClipMaskScope, snapshot: &mut PaintSnapshot| {
        project_background_text_clip_mask(
            projection,
            id,
            filter_output_clips,
            scope,
            cull,
            metrics,
            snapshot,
        );
    };
    project_inline_box_fragments(
        projection,
        id,
        selected_fragment,
        paint_space,
        include_backgrounds,
        inline_images,
        snapshot,
        local_cull,
        &mut text_clip_mask,
    );
}

fn project_box_text<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    cull: PaintCullRegion,
    metrics: &mut PaintProjectionMetrics,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    if !layout_box.style.is_visible() {
        return;
    }
    let geometry = projection.geometry(projection.world.boxes.index_of(id));
    let viewport_transform =
        projection.paint_spaces[geometry.coordinate_space.index()].local_transform();
    let transform = projection.paint_spaces[geometry.coordinate_space.index()]
        .with_outer_transform(snapshot.viewport_to_surface)
        .local_transform();
    project_text(
        layout_box,
        transform,
        cull.local_rect(viewport_transform),
        metrics,
        snapshot,
    );
}

fn unavailable_replaced_content_paint<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
) -> Option<UnavailableReplacedContentPaint>
where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &projection.world.boxes[id];
    if !layout_box.is_replaced() {
        return None;
    }
    let semantics = layout_box.element_semantics()?;
    let fallback = match semantics.category {
        LayoutElementCategory::FormControl(LayoutFormControlKind::Input(
            LayoutInputControlKind::Image,
        )) => Some(UnavailableReplacedContentPaint::OpaquePlaceholder),
        LayoutElementCategory::FormControl(_) => None,
        _ => match semantics.replaced {
            Some(LayoutReplacedKind::Canvas) => {
                Some(UnavailableReplacedContentPaint::TransparentCanvas)
            }
            // Ordinary HTML image fallback paint belongs to image projection:
            // it is a content-box outline, not an invented CSS background.
            Some(
                LayoutReplacedKind::Image | LayoutReplacedKind::Svg | LayoutReplacedKind::Frame,
            ) => None,
            Some(_) => Some(UnavailableReplacedContentPaint::OpaquePlaceholder),
            None => None,
        },
    }?;
    let ready = projection.replaced_image(id).is_some();
    (!ready).then_some(fallback)
}
