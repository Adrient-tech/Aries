use std::{collections::VecDeque, fmt::Debug, hash::Hash};

use crate::{
    LayoutBoxId, LayoutDisplay, LayoutOutputBoxId, LayoutPoint, LayoutRect, LayoutSize,
    LayoutTransform2D, LayoutViewport, LayoutWorld,
    inline::InlineLineFragment,
    style::{LayoutOverflowMode, ResolvedLayoutTransform},
};
use taffy::CoreStyle;

/// Local geometry used to resolve scrollable overflow.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OverflowBoxGeometry {
    pub(crate) border_box: LayoutRect,
    pub(crate) padding_box: LayoutRect,
    pub(crate) content_box: LayoutRect,
    pub(crate) margin_box: LayoutRect,
    pub(crate) resolved_transform: ResolvedLayoutTransform,
    pub(crate) local_scrollport: LayoutRect,
    local_overflow: LayoutRect,
}

/// Scrollable overflow with local geometry and an incremental dependency walk.
///
/// The initial build visits each numeric box and overflow edge once. Retained
/// layouts refresh only the touched boxes and their overflow ancestors.
/// The owning numeric tree is discarded when box indices or layout links
/// change, so each array uses the current world's box indices.
#[derive(Debug)]
pub(crate) struct OverflowProjection {
    geometries: Vec<OverflowBoxGeometry>,
    scrollable_overflow: Vec<LayoutRect>,
    parents: Vec<Option<LayoutOutputBoxId>>,
    children: Vec<Vec<LayoutOutputBoxId>>,
    affected: Vec<bool>,
    remaining_affected_children: Vec<usize>,
}

impl OverflowProjection {
    pub(crate) fn new<N>(world: &LayoutWorld<N>, viewport: LayoutViewport) -> Self
    where
        N: Copy + Debug + Eq + Hash,
    {
        let count = world.boxes.len();
        let geometries = world
            .boxes
            .keys()
            .map(|id| project_box(world, viewport, id))
            .collect::<Vec<_>>();
        let parents = world
            .boxes
            .keys()
            .map(|id| overflow_parent(world, id).map(|parent| world.output_id(parent)))
            .collect::<Vec<_>>();
        let mut children = vec![Vec::new(); count];
        for (index, parent) in parents.iter().copied().enumerate() {
            if let Some(parent) = parent {
                children[parent.index()].push(LayoutOutputBoxId::from_index(index));
            }
        }
        let mut projection = Self {
            scrollable_overflow: geometries
                .iter()
                .map(|geometry| geometry.local_overflow)
                .collect(),
            geometries,
            parents,
            children,
            affected: vec![false; count],
            remaining_affected_children: vec![0; count],
        };
        projection.resolve_all(world);
        projection
    }

    pub(crate) fn len(&self) -> usize {
        self.geometries.len()
    }

    pub(crate) fn geometry_and_overflow(&self, index: usize) -> (OverflowBoxGeometry, LayoutRect) {
        (self.geometries[index], self.scrollable_overflow[index])
    }

    pub(crate) fn scroll_size(&self, index: usize, reversed: taffy::Point<bool>) -> LayoutSize {
        let (geometry, overflow) = self.geometry_and_overflow(index);
        let scrollport = geometry.local_scrollport;
        let width = if reversed.x {
            scrollport.right() - overflow.x
        } else {
            overflow.right() - scrollport.x
        };
        let height = if reversed.y {
            scrollport.bottom() - overflow.y
        } else {
            overflow.bottom() - scrollport.y
        };
        LayoutSize::new(scrollport.width.max(width), scrollport.height.max(height))
    }

    pub(crate) fn refresh<N>(
        &mut self,
        world: &LayoutWorld<N>,
        viewport: LayoutViewport,
        touched: &[LayoutBoxId],
    ) -> Vec<LayoutOutputBoxId>
    where
        N: Copy + Debug + Eq + Hash,
    {
        if self.geometries.len() != world.boxes.len() {
            // Stale cache for a different box set: nothing safe to refresh.
            return Vec::new();
        }
        let mut affected = Vec::new();
        for touched in touched.iter().copied() {
            let mut current = Some(world.output_id(touched));
            while let Some(id) = current {
                let index = id.index();
                if std::mem::replace(&mut self.affected[index], true) {
                    break;
                }
                affected.push(id);
                current = self.parents[index];
            }
        }
        if affected.is_empty() {
            return affected;
        }

        for id in affected.iter().copied() {
            let index = id.index();
            let geometry = project_box(world, viewport, world.boxes.id_at(index));
            self.geometries[index] = geometry;
            self.scrollable_overflow[index] = geometry.local_overflow;
            self.remaining_affected_children[index] = self.children[index]
                .iter()
                .filter(|child| self.affected[child.index()])
                .count();
        }

        let mut ready = affected
            .iter()
            .copied()
            .filter(|id| self.remaining_affected_children[id.index()] == 0)
            .collect::<VecDeque<_>>();
        let mut resolved = 0usize;
        while let Some(id) = ready.pop_front() {
            let index = id.index();
            self.resolve_one(world, index);
            resolved = resolved.saturating_add(1);
            if let Some(parent) = self.parents[index] {
                let parent_index = parent.index();
                if !self.affected[parent_index] {
                    continue;
                }
                let remaining = &mut self.remaining_affected_children[parent_index];
                *remaining = remaining.saturating_sub(1);
                if *remaining == 0 {
                    ready.push_back(parent);
                }
            }
        }
        debug_assert_eq!(
            resolved,
            affected.len(),
            "overflow dependencies must form an acyclic forest"
        );
        for id in affected.iter().copied() {
            let index = id.index();
            self.affected[index] = false;
            self.remaining_affected_children[index] = 0;
        }
        affected
    }

    fn resolve_all<N>(&mut self, world: &LayoutWorld<N>)
    where
        N: Copy + Debug + Eq + Hash,
    {
        let mut remaining_children = self.children.iter().map(Vec::len).collect::<Vec<_>>();
        let mut ready = remaining_children
            .iter()
            .enumerate()
            .filter(|(_, remaining)| **remaining == 0)
            .map(|(index, _)| LayoutOutputBoxId::from_index(index))
            .collect::<VecDeque<_>>();
        let mut resolved = 0usize;
        while let Some(id) = ready.pop_front() {
            let index = id.index();
            self.resolve_one(world, index);
            resolved = resolved.saturating_add(1);
            if let Some(parent) = self.parents[index] {
                let remaining = &mut remaining_children[parent.index()];
                *remaining = remaining.saturating_sub(1);
                if *remaining == 0 {
                    ready.push_back(parent);
                }
            }
        }
        debug_assert_eq!(
            resolved,
            self.geometries.len(),
            "overflow dependencies must form an acyclic forest"
        );
    }

    fn resolve_one<N>(&mut self, world: &LayoutWorld<N>, index: usize)
    where
        N: Copy + Debug + Eq + Hash,
    {
        let mut overflow = self.geometries[index].local_overflow;
        for child in self.children[index].iter().copied() {
            if let Some(contribution) = self.child_contribution(world, index, child.index()) {
                overflow = overflow.union(contribution);
            }
        }
        self.scrollable_overflow[index] = overflow;
    }

    fn child_contribution<N>(
        &self,
        world: &LayoutWorld<N>,
        parent_index: usize,
        child_index: usize,
    ) -> Option<LayoutRect>
    where
        N: Copy + Debug + Eq + Hash,
    {
        let (geometry, mut visual_overflow) = self.geometry_and_overflow(child_index);
        let child_box = &world.boxes[child_index];
        let child = world.boxes.id_at(child_index);
        if clips_overflow(world, child) {
            let modes = child_box.style.overflow_modes();
            // Clip/visible does not establish a scroll container. Clip just
            // that physical axis and keep overflow on the other axis. Native
            // controls and scrolling mechanisms still clip both axes.
            let independent_clip = !world.establishes_scroll_container(child)
                && modes.contains(&LayoutOverflowMode::Clip);
            if !independent_clip || modes[0] == LayoutOverflowMode::Clip {
                visual_overflow.x = geometry.border_box.x;
                visual_overflow.width = geometry.border_box.width;
            }
            if !independent_clip || modes[1] == LayoutOverflowMode::Clip {
                visual_overflow.y = geometry.border_box.y;
                visual_overflow.height = geometry.border_box.height;
            }
        }
        let location = child_box.final_layout.location;
        let layout_translation = LayoutTransform2D::translation(location.x, location.y);
        let local_to_parent = layout_translation.concatenate(geometry.resolved_transform.transform);
        let visual_bounds = local_to_parent
            .map_rect(visual_overflow.union(geometry.border_box))
            .bounding_rect();
        let contribution = has_area(visual_bounds).then_some(visual_bounds);
        // Absolute and fixed boxes contribute their transformed overflow.
        // Floats also contribute their untransformed margin bounds.
        if child_box.style.is_absolute_positioned() || child_box.style.is_fixed_positioned() {
            return contribution;
        }

        let parent_box = &world.boxes[parent_index];
        let parent_is_grid = matches!(
            parent_box.style.display(),
            LayoutDisplay::Grid | LayoutDisplay::InlineGrid
        );
        let scrolls_in_flow_bounds =
            !parent_is_grid && world.establishes_scroll_container(world.boxes.id_at(parent_index));
        let margin_bounds = if parent_is_grid {
            // Grid tracks already supply the untransformed area. Keep the
            // item's margin bounds in the same space as its transformed box.
            local_to_parent
                .map_rect(geometry.margin_box)
                .bounding_rect()
        } else {
            let relative = if child_box.style.position() == crate::LayoutPosition::Relative {
                crate::inline::relative_atomic_inset_offset(
                    child_box.style.numeric().inset(),
                    taffy::Size {
                        width: self.geometries[parent_index].content_box.width,
                        height: self.geometries[parent_index].content_box.height,
                    },
                    parent_box.style.direction(),
                )
            } else {
                taffy::Point::ZERO
            };
            let margin_box = if scrolls_in_flow_bounds {
                extend_end_padding(
                    geometry.margin_box,
                    parent_box.final_layout.padding,
                    parent_box.style.reversed_scroll_axes(),
                )
            } else {
                geometry.margin_box
            };
            LayoutTransform2D::translation(location.x - relative.x, location.y - relative.y)
                .map_rect(margin_box)
                .bounding_rect()
        };
        // A scroller includes the layout bounds of its direct in-flow and
        // floated children, even when those bounds have zero area.
        if scrolls_in_flow_bounds || has_area(margin_bounds) {
            return Some(contribution.map_or(margin_bounds, |bounds| bounds.union(margin_bounds)));
        }
        contribution
    }
}

fn has_area(rect: LayoutRect) -> bool {
    rect.width > 0.0 && rect.height > 0.0
}

fn overflow_parent<N>(world: &LayoutWorld<N>, id: LayoutBoxId) -> Option<LayoutBoxId>
where
    N: Copy + Debug + Eq + Hash,
{
    if id == world.root || world.boxes[id].style.is_fixed_positioned() {
        return None;
    }
    world.boxes[id].layout_parent.or(Some(world.root))
}

fn local_box_rects(layout: taffy::Layout) -> (LayoutRect, LayoutRect, LayoutRect) {
    let border_box = LayoutRect::new(
        0.0,
        0.0,
        layout.size.width.max(0.0),
        layout.size.height.max(0.0),
    );
    let padding_box = inset_rect(
        border_box,
        layout.border.top,
        layout.border.right,
        layout.border.bottom,
        layout.border.left,
    );
    let content_box = inset_rect(
        padding_box,
        layout.padding.top,
        layout.padding.right,
        layout.padding.bottom,
        layout.padding.left,
    );
    (border_box, padding_box, content_box)
}

pub(crate) fn query_content_box_size<N>(world: &LayoutWorld<N>, id: LayoutBoxId) -> LayoutSize
where
    N: Copy + Debug + Eq + Hash,
{
    let (_, _, content_box) = local_box_rects(world.boxes[id].final_layout);
    LayoutSize::new(content_box.width, content_box.height)
}

/// Resolves a box's transform including the parent's `perspective`,
/// `transform-style: preserve-3d` accumulation and `backface-visibility`.
fn resolve_box_transform<N>(
    world: &LayoutWorld<N>,
    id: LayoutBoxId,
    width: f32,
    height: f32,
) -> crate::style::ResolvedLayoutTransform
where
    N: Copy + Debug + Eq + Hash,
{
    use crate::style::{hides_backface, preserves_3d_children};
    use crate::transform3d::{self, Mat4};

    let layout_box = &world.boxes[id];
    let style = &layout_box.style;
    let plain = style.resolved_2d_transform(width, height);
    if style.has_synthetic_transform() || style.aries_style_computed_values().is_none() {
        return plain;
    }
    let parent = layout_box.layout_parent;
    let parent_has_perspective = parent.is_some_and(|parent| {
        world.boxes[parent]
            .style
            .aries_style_computed_values()
            .is_some_and(|computed| {
                matches!(
                    computed.get_box().perspective,
                    style::values::generics::box_::Perspective::Length(_)
                )
            })
    });
    let parent_preserves = parent.is_some_and(|parent| preserves_3d_children(&world.boxes[parent].style));
    let hidden = hides_backface(style);
    if !parent_has_perspective && !parent_preserves && !hidden {
        return plain;
    }

    let size_of = |box_id: LayoutBoxId| {
        let size = world.boxes[box_id].final_layout.size;
        (size.width, size.height)
    };
    let projected = |box_id: LayoutBoxId| {
        let (w, h) = size_of(box_id);
        context_matrix(world, box_id, 0)
            .project_to_2d(f64::from(w) * 0.5, f64::from(h) * 0.5)
    };
    let own = projected(id);
    let mut transform = if parent_preserves {
        let parent = parent.unwrap_or(id);
        let location = layout_box.final_layout.location;
        crate::LayoutTransform2D::translation(-location.x, -location.y)
            .concatenate(
                projected(parent)
                    .inverse()
                    .unwrap_or(crate::LayoutTransform2D::IDENTITY),
            )
            .concatenate(own)
    } else {
        own
    };
    if hidden && transform3d::is_back_facing(&own) {
        transform = transform3d::collapsed();
    }
    if !transform.is_finite() {
        transform = crate::LayoutTransform2D::IDENTITY;
    }
    let _ = Mat4::IDENTITY;
    crate::style::ResolvedLayoutTransform {
        transform,
        has_unsupported_3d: false,
        establishes_property_space: style.establishes_transform_property_space()
            || transform != crate::LayoutTransform2D::IDENTITY,
    }
}

/// The exact 3D placement of a box that paint draws as its own plane.
pub(crate) struct Plane3dSpec {
    /// Box local frame -> the context root's own (untransformed) frame,
    /// including every `perspective` on the way. Row-vector convention.
    pub(crate) matrix: crate::transform3d::Mat4,
    /// Root of the 3D rendering context (the box itself when standalone).
    pub(crate) root: LayoutBoxId,
    /// Whether the plane is depth sorted with other planes of `root`.
    pub(crate) sorted: bool,
}

fn has_perspective<N>(world: &LayoutWorld<N>, id: LayoutBoxId) -> bool
where
    N: Copy + Debug + Eq + Hash,
{
    world.boxes[id]
        .style
        .aries_style_computed_values()
        .is_some_and(|computed| {
            matches!(
                computed.get_box().perspective,
                style::values::generics::box_::Perspective::Length(_)
            )
        })
}

/// Whether paint must draw `id` as a separate 3D plane: it is the root of a
/// preserve-3d context, a transformed participant of one, or a transformed
/// box whose parent applies `perspective` (which the affine pipeline can only
/// approximate).
pub(crate) fn needs_plane<N>(world: &LayoutWorld<N>, id: LayoutBoxId) -> bool
where
    N: Copy + Debug + Eq + Hash,
{
    use crate::style::preserves_3d_children;
    let layout_box = &world.boxes[id];
    let style = &layout_box.style;
    if style.has_synthetic_transform() || style.aries_style_computed_values().is_none() {
        return false;
    }
    let parent = layout_box.layout_parent;
    let parent_preserves =
        parent.is_some_and(|parent| preserves_3d_children(&world.boxes[parent].style));
    if preserves_3d_children(style) && !parent_preserves {
        return true;
    }
    if !style.establishes_transform_property_space() {
        return false;
    }
    parent_preserves || parent.is_some_and(|parent| has_perspective(world, parent))
}

pub(crate) fn plane_3d_spec<N>(world: &LayoutWorld<N>, id: LayoutBoxId) -> Option<Plane3dSpec>
where
    N: Copy + Debug + Eq + Hash,
{
    use crate::style::preserves_3d_children;
    if !needs_plane(world, id) {
        return None;
    }
    let preserves = |box_id: LayoutBoxId| {
        world.boxes[box_id]
            .layout_parent
            .is_some_and(|parent| preserves_3d_children(&world.boxes[parent].style))
    };
    let mut root = id;
    let mut guard = 0;
    while preserves(root) && guard < 64 {
        let Some(next) = world.boxes[root].layout_parent else {
            break;
        };
        root = next;
        guard += 1;
    }
    let sorted = root != id || preserves_3d_children(&world.boxes[id].style);
    Some(Plane3dSpec {
        matrix: context_matrix(world, id, 0),
        root,
        sorted,
    })
}

/// Maps a box's local frame into the frame of the root of its 3D rendering
/// context, applying each parent's `perspective` along the way.
fn context_matrix<N>(
    world: &LayoutWorld<N>,
    id: LayoutBoxId,
    depth: usize,
) -> crate::transform3d::Mat4
where
    N: Copy + Debug + Eq + Hash,
{
    use crate::style::{local_transform_matrix, parent_perspective_for_child, preserves_3d_children};
    use crate::transform3d::Mat4;

    let layout_box = &world.boxes[id];
    let size = layout_box.final_layout.size;
    let location = layout_box.final_layout.location;
    let local = layout_box.style.aries_style_computed_values().map_or(
        Mat4::IDENTITY,
        |computed| {
            local_transform_matrix(
                computed.get_box(),
                LayoutRect::new(0.0, 0.0, size.width, size.height),
            )
        },
    );
    let mut step = local.then(Mat4::translation(
        f64::from(location.x),
        f64::from(location.y),
        0.0,
    ));
    let parent = layout_box.layout_parent;
    if let Some(parent) = parent {
        let parent_box = &world.boxes[parent];
        let parent_size = parent_box.final_layout.size;
        if let Some(computed) = parent_box.style.aries_style_computed_values()
            && let Some(perspective) = parent_perspective_for_child(
                computed.get_box(),
                (parent_size.width, parent_size.height),
                (0.0, 0.0),
            )
        {
            step = step.then(perspective.matrix());
        }
        if depth < 64 && preserves_3d_children(&parent_box.style) {
            return step.then(context_matrix(world, parent, depth + 1));
        }
    }
    step.then(Mat4::translation(
        -f64::from(location.x),
        -f64::from(location.y),
        0.0,
    ))
}

pub(crate) fn project_box<N>(
    world: &LayoutWorld<N>,
    viewport: LayoutViewport,
    id: LayoutBoxId,
) -> OverflowBoxGeometry
where
    N: Copy + Debug + Eq + Hash,
{
    let layout_box = &world.boxes[id];
    let layout = layout_box.final_layout;
    let is_root = id == world.root;
    let (border_box, padding_box, content_box) = local_box_rects(layout);
    let margin_box = outset_rect(
        border_box,
        layout.margin.top,
        layout.margin.right,
        layout.margin.bottom,
        layout.margin.left,
    );
    let resolved_transform = resolve_box_transform(world, id, border_box.width, border_box.height);
    let local_scrollport = if is_root {
        LayoutRect::new(
            0.0,
            0.0,
            viewport.css_width as f32,
            viewport.css_height as f32,
        )
    } else {
        padding_box
    };
    // Taffy's scrollable_overflow_rect is relative to a logical scroll origin,
    // not the physical top-left. It also already aggregates descendants.
    // Reusing its right/bottom here both mirrors mixed-direction overflow and
    // double counts it when resolve_one adds the physical descendants below.
    // Start with this box's scrollport and own inline fragments; aggregate
    // descendant bounds exactly once in the physical coordinate system.
    let mut local_overflow = local_scrollport;
    if is_root {
        local_overflow = local_overflow.union(padding_box);
    }
    if let Some(grid) = world.grid_layout_outputs.get(&id) {
        // Track bounds already include physical border/padding/gaps and
        // alignment. Empty or undersized items must not erase a large grid
        // area, and overflowing items must not enlarge that untransformed area.
        let reversed = layout_box.style.reversed_scroll_axes();
        let padding = if world.establishes_scroll_container(id) {
            layout.padding
        } else {
            taffy::Rect::ZERO
        };
        let (left, right) = grid_track_overflow_axis(
            grid.track_bounds.horizontal_components(),
            local_overflow.x,
            local_overflow.right(),
            if reversed.x {
                padding.left
            } else {
                padding.right
            },
            reversed.x,
        );
        let (top, bottom) = grid_track_overflow_axis(
            grid.track_bounds.vertical_components(),
            local_overflow.y,
            local_overflow.bottom(),
            if reversed.y {
                padding.top
            } else {
                padding.bottom
            },
            reversed.y,
        );
        local_overflow = LayoutRect::new(left, top, right - left, bottom - top);
    }
    if let Some(context) = layout_box.inline_layout.as_ref() {
        let origin = world.inline_content_origin(id);
        let inline_bounds = |rect| {
            let rect = offset_rect(rect, origin);
            if world.establishes_scroll_container(id) {
                extend_end_padding(
                    rect,
                    layout.padding,
                    layout_box.style.reversed_scroll_axes(),
                )
            } else {
                rect
            }
        };
        let rtl = context
            .laid_out
            .as_ref()
            .is_some_and(|layout| layout.is_rtl());
        for line in &context.fragments.lines {
            local_overflow = local_overflow.union(inline_bounds(line.scrollable_rect(rtl)));
        }
        for fragment in context.fragments.text.iter(&context.source_map) {
            let line = &context.fragments.lines[fragment.line_index];
            let rect = inline_scrollable_rect(fragment.rect, line, rtl);
            local_overflow = local_overflow.union(inline_bounds(rect));
        }
        // These are structural inline boxes. Atomic boxes and their descendants
        // contribute their own overflow through child_contribution instead.
        for fragment in &context.fragments.boxes {
            let line = &context.fragments.lines[fragment.line_index];
            let rect = inline_scrollable_rect(fragment.rect, line, rtl);
            local_overflow = local_overflow.union(inline_bounds(rect));
        }
    }
    OverflowBoxGeometry {
        border_box,
        padding_box,
        content_box,
        margin_box,
        resolved_transform,
        local_scrollport,
        local_overflow,
    }
}

fn inline_scrollable_rect(
    mut rect: LayoutRect,
    line: &InlineLineFragment,
    rtl: bool,
) -> LayoutRect {
    let scrollable = line.scrollable_rect(rtl);
    if scrollable != line.rect {
        let left = rect.x.max(scrollable.x);
        let right = rect.right().min(scrollable.right());
        rect.x = left.min(right);
        rect.width = (right - left).max(0.0);
    }
    rect
}

fn grid_track_overflow_axis(
    bounds: taffy::Line<f32>,
    start: f32,
    end: f32,
    end_padding: f32,
    reversed: bool,
) -> (f32, f32) {
    (
        start.min(bounds.start - if reversed { end_padding } else { 0.0 }),
        end.max(bounds.end + if reversed { 0.0 } else { end_padding }),
    )
}

fn extend_end_padding(
    mut rect: LayoutRect,
    padding: taffy::Rect<f32>,
    reversed: taffy::Point<bool>,
) -> LayoutRect {
    let x = if reversed.x {
        padding.left
    } else {
        padding.right
    };
    let y = if reversed.y {
        padding.top
    } else {
        padding.bottom
    };
    if reversed.x {
        rect.x -= x;
    }
    if reversed.y {
        rect.y -= y;
    }
    rect.width += x;
    rect.height += y;
    rect
}

fn clips_overflow<N>(world: &LayoutWorld<N>, id: LayoutBoxId) -> bool
where
    N: Copy + Debug + Eq + Hash,
{
    if id == world.root {
        world.viewport_scroll_policy.clips_overflow()
    } else if world.is_viewport_defining_body(id) {
        false
    } else {
        world.boxes[id].style.clips_overflow()
    }
}

pub(crate) fn inset_rect(
    rect: LayoutRect,
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
) -> LayoutRect {
    let top = top.max(0.0);
    let right = right.max(0.0);
    let bottom = bottom.max(0.0);
    let left = left.max(0.0);
    LayoutRect::new(
        rect.x + left,
        rect.y + top,
        (rect.width - left - right).max(0.0),
        (rect.height - top - bottom).max(0.0),
    )
}

pub(crate) fn outset_rect(
    rect: LayoutRect,
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
) -> LayoutRect {
    LayoutRect::new(
        rect.x - left,
        rect.y - top,
        (rect.width + left + right).max(0.0),
        (rect.height + top + bottom).max(0.0),
    )
}

pub(crate) fn offset_rect(rect: LayoutRect, offset: LayoutPoint) -> LayoutRect {
    LayoutRect::new(
        rect.x + offset.x,
        rect.y + offset.y,
        rect.width,
        rect.height,
    )
}
