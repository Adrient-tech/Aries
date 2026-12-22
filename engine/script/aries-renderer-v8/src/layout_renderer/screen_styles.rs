use std::collections::HashMap;

use style::{
    invalidation::element::restyle_hints::RestyleHint, servo::restyle_damage::ServoRestyleDamage,
};

use crate::{
    document_runtime::DomHandle, native_bridge::PageScriptHost,
    style_engine::StyleInvalidationScope,
};

use super::style_resolver::layout_style_read_scope;

/// Settle outstanding selector work while the current screen layout may still
/// be reused. The caller checks canonical paint damage after settling the paths.
/// Settles the restyle targets. Returns `None` when a layout pass is
/// needed, or the inline `<svg>` roots whose inside changed: those keep
/// their CSS box and only need their own SVG solved again.
pub(crate) fn screen_targets_allow_layout_reuse(
    runtime: &PageScriptHost,
    document: DomHandle,
    targets: Vec<(DomHandle, StyleInvalidationScope)>,
    after: u64,
    supported_damage: ServoRestyleDamage,
) -> Option<Vec<DomHandle>> {
    let host = runtime.dom_host();
    // The outermost `<svg>` that contains a node (not the node itself when
    // it is that `<svg>`, whose own box could change size).
    let svg_root_inside = |node: DomHandle| {
        let outer = std::iter::successors(Some(node), |&node| host.parent_node(node))
            .filter(|&node| host.svg_element(node).is_some())
            .last()?;
        (outer != node).then_some(outer)
    };
    let in_svg = |node: DomHandle| {
        std::iter::successors(Some(node), |&node| host.parent_node(node))
            .any(|node| host.svg_element(node).is_some())
    };
    // Slot inheritance needs the layout pass; so does a change to an outer
    // `<svg>` element itself.
    if targets.iter().any(|&(root, _)| {
        !host.is_connected(root)
            || host.owner_document_handle(root) != Some(document)
            || host.containing_shadow_root(root).is_some()
            || (in_svg(root) && svg_root_inside(root).is_none())
    }) {
        return None;
    }
    let mut svg_roots = Vec::new();
    let viewport = runtime.layout_viewport_for_document(document);
    let mut observation = layout_style_read_scope(runtime, document, viewport, None);
    let mut visited = HashMap::new();
    let resolved = observation.with_resolution_pass(document, |pass| {
        let mut remaining = targets;
        while let Some((handle, scope)) = remaining.pop() {
            if visited.get(&handle).is_some_and(|&seen| seen >= scope) {
                continue;
            }
            visited.insert(handle, scope);
            if host.shadow_root_handle(handle).is_some()
                || host.assigned_slot_for_node(handle).is_some()
            {
                return false;
            }
            // Inside an SVG any damage is fine: the SVG is solved again on
            // its own and its CSS box does not move.
            let svg_root = svg_root_inside(handle);
            if svg_root.is_none() && in_svg(handle) {
                return false;
            }
            let damage = if svg_root.is_some() {
                ServoRestyleDamage::all()
            } else {
                supported_damage
            };
            let Some(child_hint) = pass.resolve_screen_target_for_reuse(handle, after, damage)
            else {
                return false;
            };
            if let Some(root) = svg_root
                && !svg_roots.contains(&root)
            {
                svg_roots.push(root);
            }
            let subtree =
                scope == StyleInvalidationScope::Subtree || child_hint.will_recascade_subtree();
            if subtree || !child_hint.is_empty() {
                let child_scope = if subtree {
                    StyleInvalidationScope::Subtree
                } else {
                    StyleInvalidationScope::Element
                };
                let only_reset = !subtree
                    && child_hint.contains(RestyleHint::RECASCADE_SELF_IF_INHERIT_RESET_STYLE);
                remaining.extend(host.child_handles(handle).filter_map(|child| {
                    (host.node(child).is_some_and(|node| node.is_element())
                        && (!only_reset || pass.may_inherit_reset_style(child)))
                    .then_some((child, child_scope))
                }));
            }
        }
        true
    });
    if aries_trace::cpu_profile_enabled() {
        tracing::info!(
            target: "aries_cpu_profile",
            stage = "screen_style_validation",
            document = document.index_u32(),
            visited_nodes = visited.len(),
            resolved,
        );
    }
    resolved.then_some(svg_roots)
}
