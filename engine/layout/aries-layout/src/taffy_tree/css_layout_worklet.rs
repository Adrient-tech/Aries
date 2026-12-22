//! `display: layout(<name>)`: the CSS Layout API.
//! <https://drafts.css-houdini.org/css-layout-api/>
//!
//! A `layout()` box is first laid out by the ordinary flow-root algorithm, so
//! its own size, out-of-flow descendants, floats and overflow behave exactly
//! like the fallback the spec prescribes for an unregistered name. When the
//! worklet class is registered, this module then asks the worklet thread for
//! the real result while the pass waits. Every
//! `child.layoutNextFragment(constraints)` and `child.intrinsicSizes()` call
//! the worklet makes is answered by measuring that child here. The worklet's
//! placements overwrite the flow positions of the in-flow children, and its
//! `blockSize` replaces the content block size when the author left `height`
//! (or `width` in a vertical writing mode) at `auto`.

use super::*;
use crate::css_worklet::{
    LayoutWorkletChildConstraints, LayoutWorkletChildFragment, LayoutWorkletChildren,
    LayoutWorkletConstraints, LayoutWorkletIntrinsicSizes, LayoutWorkletRequest, css_worklet_host,
    input_property_values,
};

/// A value that is usable as a CSS length.
fn finite(value: Option<f32>) -> Option<f32> {
    value.filter(|value| value.is_finite() && *value >= 0.0)
}

/// Maps a logical (inline, block) pair onto physical (width, height).
fn physical<T>(horizontal: bool, inline: T, block: T) -> Size<T> {
    if horizontal {
        Size {
            width: inline,
            height: block,
        }
    } else {
        Size {
            width: block,
            height: inline,
        }
    }
}

/// `[inline-start, inline-end, block-start, block-end]` of a physical rect.
fn logical_edges(rect: &taffy::Rect<f32>, writing_mode: taffy::WritingMode, rtl: bool) -> [f32; 4] {
    use taffy::WritingMode::{HorizontalTb, SidewaysLr, SidewaysRl, VerticalLr, VerticalRl};
    match writing_mode {
        HorizontalTb if rtl => [rect.right, rect.left, rect.top, rect.bottom],
        HorizontalTb => [rect.left, rect.right, rect.top, rect.bottom],
        VerticalLr | SidewaysLr => [rect.top, rect.bottom, rect.left, rect.right],
        VerticalRl | SidewaysRl => [rect.top, rect.bottom, rect.right, rect.left],
    }
}

/// Answers the worklet's child calls by measuring boxes of the live tree.
struct WorkletChildren<'a, N: Copy + Debug + Eq + Hash> {
    world: &'a mut LayoutWorld<N>,
    children: Vec<NodeId>,
    base: LayoutInput,
    writing_mode: taffy::WritingMode,
}

impl<N: Copy + Debug + Eq + Hash> LayoutWorkletChildren for WorkletChildren<'_, N> {
    fn layout_child(
        &mut self,
        index: usize,
        constraints: &LayoutWorkletChildConstraints,
    ) -> LayoutWorkletChildFragment {
        let Some(&child) = self.children.get(index) else {
            return LayoutWorkletChildFragment::default();
        };
        let horizontal = self.writing_mode.is_horizontal();
        let available = |value: Option<f32>| {
            finite(value).map_or(AvailableSpace::MaxContent, AvailableSpace::Definite)
        };
        let inputs = LayoutInput {
            run_mode: RunMode::ComputeSize,
            axis: taffy::RequestedAxis::Both,
            known_dimensions: physical(
                horizontal,
                finite(constraints.fixed_inline_size),
                finite(constraints.fixed_block_size),
            ),
            known_dimensions_are_definite: Size {
                width: true,
                height: true,
            },
            parent_size: physical(
                horizontal,
                finite(constraints.percentage_inline_size),
                finite(constraints.percentage_block_size),
            ),
            available_space: physical(
                horizontal,
                available(constraints.available_inline_size),
                available(constraints.available_block_size),
            ),
            vertical_margins_are_collapsible: Line::FALSE,
            parent_writing_mode: self.writing_mode,
            ..self.base
        };
        let output = self.world.compute_child_layout(child, inputs);
        let (inline_size, block_size) = if horizontal {
            (output.size.width, output.size.height)
        } else {
            (output.size.height, output.size.width)
        };
        LayoutWorkletChildFragment {
            inline_size,
            block_size,
            baseline: horizontal.then_some(output.baselines.first).flatten(),
        }
    }

    fn child_intrinsic_sizes(&mut self, index: usize) -> LayoutWorkletIntrinsicSizes {
        let Some(&child) = self.children.get(index) else {
            return LayoutWorkletIntrinsicSizes::default();
        };
        let horizontal = self.writing_mode.is_horizontal();
        let axis = if horizontal {
            taffy::RequestedAxis::Horizontal
        } else {
            taffy::RequestedAxis::Vertical
        };
        let mut measure = |inline: AvailableSpace| {
            let inputs = LayoutInput {
                run_mode: RunMode::ComputeSize,
                axis,
                known_dimensions: Size::NONE,
                known_dimensions_are_definite: Size {
                    width: true,
                    height: true,
                },
                parent_size: Size::NONE,
                available_space: physical(horizontal, inline, AvailableSpace::MaxContent),
                vertical_margins_are_collapsible: Line::FALSE,
                parent_writing_mode: self.writing_mode,
                ..self.base
            };
            let output = self.world.compute_child_layout(child, inputs);
            if horizontal {
                output.size.width
            } else {
                output.size.height
            }
        };
        LayoutWorkletIntrinsicSizes {
            min_content_size: measure(AvailableSpace::MinContent),
            max_content_size: measure(AvailableSpace::MaxContent),
        }
    }
}

impl<N: Copy + Debug + Eq + Hash> LayoutWorld<N> {
    /// The worklet name of a box whose computed `display` is `layout(...)`.
    fn css_layout_worklet_name(&self, id: LayoutBoxId) -> Option<String> {
        let computed = self.boxes[id].style.aries_style_computed_values()?;
        // Reading the id first keeps the common case (no worklet) free of
        // any string work.
        computed.clone_display().layout_worklet_id()?;
        crate::css_worklet::layout_worklet_name(computed)
    }

    /// Applies the layout worklet of `node_id`, if it has one, to the flow
    /// result `output`. Returns `output` unchanged when the box has no
    /// worklet, the class is not registered, or the worklet fails.
    pub(super) fn apply_css_layout_worklet(
        &mut self,
        node_id: NodeId,
        inputs: LayoutInput,
        mut output: LayoutOutput,
    ) -> LayoutOutput {
        if inputs.run_mode == RunMode::PerformHiddenLayout || self.is_viewport_taffy_node(node_id) {
            return output;
        }
        let id = LayoutBoxId::from_taffy(node_id);
        let Some(name) = self.css_layout_worklet_name(id) else {
            return output;
        };
        {
            let layout_box = &self.boxes[id];
            if layout_box.inline_formatting_context
                || layout_box.is_replaced()
                || !matches!(
                    layout_box.kind,
                    LayoutBoxKind::PrincipalBlock
                        | LayoutBoxKind::PrincipalFlowRoot
                        | LayoutBoxKind::PrincipalInlineBlock
                )
            {
                return output;
            }
        }
        let Some(host) = css_worklet_host() else {
            return output;
        };
        let Some(definition) = host.layout_definition(&name) else {
            return output;
        };

        let writing_mode = self.get_writing_mode(node_id);
        let horizontal = writing_mode.is_horizontal();
        let rtl = horizontal
            && self.boxes[id].style.numeric().direction() == taffy::Direction::Rtl;

        // Box edges, resolved against the containing block's width.
        let (padding, border, block_is_auto) = {
            let style = self.boxes[id].style.numeric();
            let base = inputs.parent_size.width;
            let padding = style
                .padding()
                .resolve_or_zero(base, resolve_aries_style_calc_value);
            let border = style
                .border()
                .resolve_or_zero(base, resolve_aries_style_calc_value);
            let size = style.size();
            let block = if horizontal { size.height } else { size.width };
            (padding, border, block == Dimension::auto())
        };
        let scrollbar = self.get_scrollbar_insets(node_id);
        let padding_edges = logical_edges(&padding, writing_mode, rtl);
        let border_edges = logical_edges(&border, writing_mode, rtl);
        let scrollbar_edges = logical_edges(&scrollbar, writing_mode, rtl);
        let inset_inline = padding_edges[0]
            + padding_edges[1]
            + border_edges[0]
            + border_edges[1]
            + scrollbar_edges[0]
            + scrollbar_edges[1];
        let inset_block = padding_edges[2]
            + padding_edges[3]
            + border_edges[2]
            + border_edges[3]
            + scrollbar_edges[2]
            + scrollbar_edges[3];

        // In-flow children: the worklet never sees hidden, floated or
        // out-of-flow boxes. Those stay with the flow algorithm.
        let mut children = Vec::new();
        let mut child_properties = Vec::new();
        for index in 0..self.child_count(node_id) {
            let child = self.get_child_id(node_id, index);
            let child_id = LayoutBoxId::from_taffy(child);
            let child_box = &self.boxes[child_id];
            if child_box.style.numeric().display() == Display::None
                || child_box.style.is_out_of_flow()
                || box_is_effectively_floated(self, child_id)
            {
                continue;
            }
            child_properties.push(
                child_box
                    .style
                    .aries_style_computed_values()
                    .map(|computed| {
                        input_property_values(computed, &definition.child_input_properties)
                    })
                    .unwrap_or_default(),
            );
            children.push(child);
        }
        let properties = self.boxes[id]
            .style
            .aries_style_computed_values()
            .map(|computed| input_property_values(computed, &definition.input_properties))
            .unwrap_or_default();

        let (box_inline, box_block) = if horizontal {
            (output.size.width, output.size.height)
        } else {
            (output.size.height, output.size.width)
        };
        let content_inline = (box_inline - inset_inline).max(0.0);
        let known_block = finite(if horizontal {
            inputs.known_dimensions.height
        } else {
            inputs.known_dimensions.width
        })
        .map(|value| (value - inset_block).max(0.0));
        let available_block = match if horizontal {
            inputs.available_space.height
        } else {
            inputs.available_space.width
        } {
            AvailableSpace::Definite(value) => Some((value - inset_block).max(0.0)),
            _ => None,
        };
        let request = LayoutWorkletRequest {
            name,
            constraints: LayoutWorkletConstraints {
                available_inline_size: Some(content_inline),
                available_block_size: known_block.or(available_block),
                fixed_inline_size: Some(content_inline),
                fixed_block_size: known_block,
                percentage_inline_size: Some(content_inline),
                percentage_block_size: known_block,
            },
            border: border_edges,
            padding: padding_edges,
            scrollbar: scrollbar_edges,
            properties,
            child_properties,
        };

        // Intrinsic inline size: answered by `intrinsicSizes()` when the class
        // defines it, for min-content and max-content requests.
        let inline_axis = if horizontal {
            taffy::RequestedAxis::Horizontal
        } else {
            taffy::RequestedAxis::Vertical
        };
        let inline_available = if horizontal {
            inputs.available_space.width
        } else {
            inputs.available_space.height
        };
        let inline_known = if horizontal {
            inputs.known_dimensions.width
        } else {
            inputs.known_dimensions.height
        };
        if definition.has_intrinsic_sizes
            && inputs.run_mode == RunMode::ComputeSize
            && inputs.axis == inline_axis
            && inline_known.is_none()
            && matches!(
                inline_available,
                AvailableSpace::MinContent | AvailableSpace::MaxContent
            )
        {
            let mut adapter = WorkletChildren {
                world: &mut *self,
                children: children.clone(),
                base: inputs,
                writing_mode,
            };
            if let Some(sizes) = host.run_intrinsic_sizes(&request, &mut adapter) {
                let value = if matches!(inline_available, AvailableSpace::MinContent) {
                    sizes.min_content_size
                } else {
                    sizes.max_content_size
                };
                if value.is_finite() {
                    let box_size = value.max(0.0) + inset_inline;
                    if horizontal {
                        output.size.width = box_size;
                    } else {
                        output.size.height = box_size;
                    }
                }
            }
            return output;
        }

        let result = {
            let mut adapter = WorkletChildren {
                world: &mut *self,
                children: children.clone(),
                base: inputs,
                writing_mode,
            };
            host.run_layout(&request, &mut adapter)
        };
        let Some(result) = result else {
            return output;
        };

        // The container's block size.
        if block_is_auto && known_block.is_none() {
            if result.block_size.is_finite() {
                let new_block = result.block_size.max(0.0) + inset_block;
                if horizontal {
                    output.size.height = new_block;
                } else {
                    output.size.width = new_block;
                }
                if let Some(area) = output.oof_positioning_area.as_mut() {
                    if horizontal {
                        area.size.height += new_block - box_block;
                    } else {
                        area.size.width += new_block - box_block;
                    }
                }
            }
        }
        if let (true, Some(baseline)) = (horizontal, result.baseline)
            && baseline.is_finite()
        {
            output.baselines.first =
                Some(baseline + border_edges[2] + padding_edges[2] + scrollbar_edges[2]);
        }

        if inputs.run_mode != RunMode::PerformLayout {
            return output;
        }

        // Final layout: every placed child is laid out at its fragment size
        // and positioned; a child the worklet did not place is hidden.
        let box_width = output.size.width;
        let mut placed = vec![false; children.len()];
        let mut overflow_right = output.scrollable_overflow_rect.right;
        let mut overflow_bottom = output.scrollable_overflow_rect.bottom;
        for placement in &result.placements {
            let Some(&child) = children.get(placement.child_index) else {
                continue;
            };
            if ![
                placement.inline_offset,
                placement.block_offset,
                placement.inline_size,
                placement.block_size,
            ]
            .into_iter()
            .all(f32::is_finite)
            {
                continue;
            }
            placed[placement.child_index] = true;
            let fragment = physical(
                horizontal,
                placement.inline_size.max(0.0),
                placement.block_size.max(0.0),
            );
            let child_inputs = LayoutInput {
                run_mode: RunMode::PerformLayout,
                axis: taffy::RequestedAxis::Both,
                known_dimensions: Size {
                    width: Some(fragment.width),
                    height: Some(fragment.height),
                },
                known_dimensions_are_definite: Size {
                    width: true,
                    height: true,
                },
                parent_size: physical(horizontal, Some(content_inline), known_block),
                available_space: Size {
                    width: AvailableSpace::Definite(fragment.width),
                    height: AvailableSpace::Definite(fragment.height),
                },
                vertical_margins_are_collapsible: Line::FALSE,
                parent_writing_mode: writing_mode,
                ..inputs
            };
            let child_output = self.compute_child_layout(child, child_inputs);

            let inline_from_start =
                border_edges[0] + padding_edges[0] + scrollbar_edges[0] + placement.inline_offset;
            let block_from_start =
                border_edges[2] + padding_edges[2] + scrollbar_edges[2] + placement.block_offset;
            let location = if horizontal {
                Point {
                    x: if rtl {
                        box_width - inline_from_start - fragment.width
                    } else {
                        inline_from_start
                    },
                    y: block_from_start,
                }
            } else {
                Point {
                    x: if matches!(
                        writing_mode,
                        taffy::WritingMode::VerticalRl | taffy::WritingMode::SidewaysRl
                    ) {
                        box_width - block_from_start - fragment.width
                    } else {
                        block_from_start
                    },
                    y: inline_from_start,
                }
            };
            let (child_padding, child_border) = {
                let style = self.boxes[LayoutBoxId::from_taffy(child)].style.numeric();
                let base = Some(content_inline);
                (
                    style
                        .padding()
                        .resolve_or_zero(base, resolve_aries_style_calc_value),
                    style
                        .border()
                        .resolve_or_zero(base, resolve_aries_style_calc_value),
                )
            };
            self.set_unrounded_layout(
                child,
                &Layout {
                    order: placement.child_index as u32,
                    location,
                    size: child_output.size,
                    scrollable_overflow_rect: child_output.scrollable_overflow_rect,
                    border: child_border,
                    padding: child_padding,
                    ..Layout::new()
                },
            );
            overflow_right = overflow_right.max(location.x + child_output.size.width - border.left);
            overflow_bottom =
                overflow_bottom.max(location.y + child_output.size.height - border.top);
        }
        for (index, child) in children.iter().enumerate() {
            if !placed[index] {
                compute_hidden_layout(self, *child);
            }
        }
        output.scrollable_overflow_rect.right = overflow_right;
        output.scrollable_overflow_rect.bottom = overflow_bottom;
        output
    }
}
