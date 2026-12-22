//! Masonry layout: `display: grid-lanes` and `grid-template-rows: masonry`
//! (or `grid-template-columns: masonry`).
//! <https://drafts.csswg.org/css-grid-3/>
//!
//! The grid algorithm first sizes the lane tracks and places every item in a
//! lane (auto-placed items in grid order, explicitly placed items in their
//! declared lanes). This pass then packs the items along the stacking axis:
//! each auto-placed item moves to the lane span whose running end is lowest,
//! explicitly placed items keep their lanes, and every item starts right after
//! the previous item of its lanes plus the stacking-axis gap. Lanes whose
//! running ends differ by at most the item tolerance (1em) count as tied. The container's
//! stacking-axis content size becomes the tallest lane when it is `auto`.

use super::*;

/// One lane span occupied by an in-flow item.
#[derive(Clone, Copy)]
struct LaneItem {
    id: LayoutBoxId,
    /// First lane and the number of lanes the item spans.
    first: usize,
    span: usize,
    /// Whether the item's lane position was declared in CSS.
    explicit: bool,
}

fn item_has_explicit_lane(style: &crate::ResolvedLayoutStyle, stacks_vertically: bool) -> bool {
    let Some(computed) = style.aries_style_computed_values() else {
        return false;
    };
    let position = computed.get_position();
    if stacks_vertically {
        !position.grid_column_start.is_auto()
    } else {
        !position.grid_row_start.is_auto()
    }
}

impl<N> LayoutWorld<N>
where
    N: Copy + Debug + Eq + Hash,
{
    /// Repacks a masonry container after the grid algorithm placed its items.
    pub(super) fn apply_masonry_layout(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        output: LayoutOutput,
    ) -> LayoutOutput {
        if self.is_viewport_taffy_node(node_id) {
            return output;
        }
        let id = LayoutBoxId::from_taffy(node_id);
        let Some(vertical) = self.boxes[id].style.masonry_stacks_vertically() else {
            return output;
        };
        if !self.boxes[id].style.display().is_grid_container() {
            return output;
        }
        // Size-only requests did not position the items. Lay the container
        // out once so the lanes and item sizes are known.
        let output = if inputs.run_mode == RunMode::PerformLayout {
            output
        } else {
            let full = LayoutInput {
                run_mode: RunMode::PerformLayout,
                ..inputs
            };
            let laid_out = self.compute_child_layout_for_box(node_id, full, None, None);
            let packed = self.pack_masonry(id, full, laid_out, vertical);
            let mut result = output;
            result.size = packed.size;
            result.scrollable_overflow_rect = packed.scrollable_overflow_rect;
            return result;
        };
        self.pack_masonry(id, inputs, output, vertical)
    }

    fn pack_masonry(
        &mut self,
        id: LayoutBoxId,
        inputs: LayoutInput,
        mut output: LayoutOutput,
        vertical: bool,
    ) -> LayoutOutput {
        let container_layout = self.boxes[id].unrounded_layout;
        let style = self.boxes[id].style.numeric();
        let border = container_layout.border;
        let padding = container_layout.padding;
        let gap = style.gap();
        let content_extent = if vertical {
            output.size.height - border.top - border.bottom - padding.top - padding.bottom
        } else {
            output.size.width - border.left - border.right - padding.left - padding.right
        };
        let stack_gap = if vertical {
            gap.height
                .resolve_or_zero(Some(content_extent.max(0.0)), resolve_aries_style_calc_value)
        } else {
            gap.width
                .resolve_or_zero(Some(content_extent.max(0.0)), resolve_aries_style_calc_value)
        };
        let stack_start = if vertical {
            border.top + padding.top
        } else {
            border.left + padding.left
        };

        // In-flow items in order-modified document order.
        let mut children: Vec<LayoutBoxId> = self.boxes[id]
            .layout_children
            .iter()
            .copied()
            .filter(|&child| {
                let child_style = &self.boxes[child].style;
                !child_style.is_absolute_positioned()
                    && !child_style.is_fixed_positioned()
                    && child_style.display() != crate::LayoutDisplay::None
            })
            .collect();
        children.sort_by_key(|&child| self.boxes[child].style.order());
        if children.is_empty() {
            return output;
        }

        // Lanes are the distinct cross-axis start edges the grid produced.
        let cross_start = |layout: &Layout| {
            if vertical {
                layout.location.x - layout.margin.left
            } else {
                layout.location.y - layout.margin.top
            }
        };
        let cross_end = |layout: &Layout| {
            if vertical {
                layout.location.x + layout.size.width + layout.margin.right
            } else {
                layout.location.y + layout.size.height + layout.margin.bottom
            }
        };
        let mut lane_starts: Vec<f32> = children
            .iter()
            .map(|&child| cross_start(&self.boxes[child].unrounded_layout))
            .collect();
        lane_starts.sort_by(f32::total_cmp);
        lane_starts.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        let lane_count = lane_starts.len().max(1);
        let lane_of = |position: f32| {
            lane_starts
                .iter()
                .enumerate()
                .min_by(|a, b| (a.1 - position).abs().total_cmp(&(b.1 - position).abs()))
                .map_or(0, |(index, _)| index)
        };

        let items: Vec<LaneItem> = children
            .iter()
            .map(|&child| {
                let layout = self.boxes[child].unrounded_layout;
                let first = lane_of(cross_start(&layout));
                let last_edge = cross_end(&layout);
                let span = lane_starts
                    .iter()
                    .enumerate()
                    .skip(first + 1)
                    .take_while(|(_, start)| **start < last_edge - 0.5)
                    .count()
                    + 1;
                LaneItem {
                    id: child,
                    first,
                    span: span.min(lane_count - first).max(1),
                    explicit: item_has_explicit_lane(&self.boxes[child].style, vertical),
                }
            })
            .collect();

        let tolerance = self.boxes[id].style.font_size().max(0.0);
        let mut lane_end = vec![stack_start; lane_count];
        let mut lane_used = vec![false; lane_count];
        for item in items {
            let span_end = |first: usize| {
                (first..first + item.span)
                    .map(|lane| lane_end[lane] + if lane_used[lane] { stack_gap } else { 0.0 })
                    .fold(f32::MIN, f32::max)
            };
            let first = if item.explicit {
                item.first
            } else {
                // The lowest running end wins. Lanes within `item-tolerance`
                // (initial value 1em) of it count as tied, and ties keep the
                // earliest lane, so items do not zig-zag over tiny height
                // differences.
                let best = (0..=lane_count - item.span)
                    .map(span_end)
                    .fold(f32::MAX, f32::min);
                (0..=lane_count - item.span)
                    .find(|lane| span_end(*lane) <= best + tolerance)
                    .unwrap_or(item.first)
            };
            let start = span_end(first);
            let cross_delta = lane_starts[first] - lane_starts[item.first];
            let layout = &mut self.boxes[item.id].unrounded_layout;
            if vertical {
                layout.location.x += cross_delta;
                layout.location.y = start + layout.margin.top;
            } else {
                layout.location.y += cross_delta;
                layout.location.x = start + layout.margin.left;
            }
            let end = if vertical {
                layout.location.y + layout.size.height + layout.margin.bottom
            } else {
                layout.location.x + layout.size.width + layout.margin.right
            };
            for lane in first..first + item.span {
                lane_end[lane] = end;
                lane_used[lane] = true;
            }
            self.record_numeric_layout_touch(item.id);
        }

        let tallest = lane_end.iter().copied().fold(stack_start, f32::max);
        let known = if vertical {
            inputs.known_dimensions.height
        } else {
            inputs.known_dimensions.width
        };
        if known.is_none() {
            let style = self.boxes[id].style.numeric();
            let (min, max) = if vertical {
                (style.min_size().height, style.max_size().height)
            } else {
                (style.min_size().width, style.max_size().width)
            };
            let basis = if vertical {
                inputs.parent_size.height
            } else {
                inputs.parent_size.width
            };
            let min = min.maybe_resolve(basis, resolve_aries_style_calc_value);
            let max = max.maybe_resolve(basis, resolve_aries_style_calc_value);
            let end_edge = if vertical {
                padding.bottom + border.bottom
            } else {
                padding.right + border.right
            };
            let mut extent = tallest + end_edge;
            if let Some(max) = max {
                extent = extent.min(max);
            }
            if let Some(min) = min {
                extent = extent.max(min);
            }
            if vertical {
                output.size.height = extent;
                self.boxes[id].unrounded_layout.size.height = extent;
            } else {
                output.size.width = extent;
                self.boxes[id].unrounded_layout.size.width = extent;
            }
        }
        if vertical {
            output.scrollable_overflow_rect.bottom =
                output.scrollable_overflow_rect.bottom.max(tallest);
        } else {
            output.scrollable_overflow_rect.right =
                output.scrollable_overflow_rect.right.max(tallest);
        }
        output
    }
}
