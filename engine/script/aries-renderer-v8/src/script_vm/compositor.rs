//! Page-thread side of the compositor: the facts it needs with each frame
//! (where the page must see wheel and touch input first, whether keyboard
//! scrolling may run without the page), and applying the scroll offsets the
//! compositor reports back (which fires `scroll` and runs scroll-linked work).

use super::*;
use crate::document_runtime::{DomHandle, EventTargetHandle};

/// Events whose default action is a scroll and that a page listener can cancel.
const SCROLL_CANCELING_EVENTS: [&str; 4] = ["wheel", "mousewheel", "touchstart", "touchmove"];
/// Events whose default action is a keyboard scroll.
const KEY_EVENTS: [&str; 2] = ["keydown", "keypress"];

thread_local! {
    static WHEEL_DEFAULT_SUPPRESSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While alive, wheel events run their DOM dispatch but not their scroll
/// default action: the compositor already scrolled for them.
pub(crate) struct SuppressWheelDefault(bool);

impl SuppressWheelDefault {
    pub(crate) fn enter() -> Self {
        Self(WHEEL_DEFAULT_SUPPRESSED.with(|flag| flag.replace(true)))
    }
}

impl Drop for SuppressWheelDefault {
    fn drop(&mut self) {
        let previous = self.0;
        WHEEL_DEFAULT_SUPPRESSED.with(|flag| flag.set(previous));
    }
}

pub(crate) fn wheel_default_suppressed() -> bool {
    WHEEL_DEFAULT_SUPPRESSED.with(std::cell::Cell::get)
}

/// Page facts sent with each compositor frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CompositorPageFacts {
    /// Rectangles in document CSS pixels where a listener may cancel a wheel
    /// or touch scroll.
    pub(crate) blocking_wheel: Vec<[f32; 4]>,
    /// A listener on the window, the document, the root or the body element:
    /// every wheel and touch scroll needs the page.
    pub(crate) blocks_whole_page: bool,
    /// Keyboard scrolling may run on the compositor: no key listener can
    /// cancel it and no text control has focus.
    pub(crate) keyboard_scroll: bool,
    /// A modal dialog is open: the background page must not scroll, so wheel
    /// and touch scrolls of it reach the page first.
    pub(crate) scroll_locked: bool,
}

/// The box the page keeps still when content above it changes size
/// (scroll anchoring) and the root scroll offset it was chosen at.
#[derive(Clone)]
pub(crate) struct PageScrollAnchor {
    anchor: aries_layout::ScrollAnchor<DomHandle>,
    scroll_top: f64,
    /// Boxes the caller ruled out as anchors.
    excluded: Vec<DomHandle>,
}

impl ScriptVm {
    /// Lets the window post compositor offsets for this page's rendering
    /// opportunities. Called when a frame is published for `document`.
    pub(crate) fn bind_compositor_scroll_slot(
        &self,
        document: crate::runtime::RendererDocumentLifecycleIdentity,
    ) {
        crate::compositor_scroll_slot::bind(document, &self.compositor_scroll_slot);
    }

    /// The sources among `sources` that must not anchor because the computed
    /// `overflow-anchor` of the box or of one of its ancestors is `none`.
    fn overflow_anchor_none_sources(&self, sources: impl Iterator<Item = DomHandle>) -> Vec<DomHandle> {
        let sources: Vec<DomHandle> = sources.collect();
        let host = self._context_host.borrow();
        let dom = host.dom_host();
        // Each source with its ancestors, once each.
        let mut chains: Vec<Vec<DomHandle>> = Vec::with_capacity(sources.len());
        let mut unique: Vec<DomHandle> = Vec::new();
        for source in &sources {
            let mut chain = Vec::new();
            let mut current = Some(*source);
            while let Some(handle) = current {
                if chain.len() > 256 {
                    break;
                }
                chain.push(handle);
                if !unique.contains(&handle) {
                    unique.push(handle);
                }
                current = dom.parent_node(handle);
            }
            chains.push(chain);
        }
        let properties = ["overflow-anchor".to_owned()];
        let values = crate::native_bridge::element::computed_style_export_values_for_document_snapshot(
            &host,
            unique.iter().copied(),
            &properties,
        );
        let none: Vec<DomHandle> = unique
            .iter()
            .zip(values.iter())
            .filter(|(_, value)| value.values.first().is_some_and(|v| v.trim() == "none"))
            .map(|(handle, _)| *handle)
            .collect();
        sources
            .into_iter()
            .zip(chains)
            .filter(|(_, chain)| chain.iter().any(|handle| none.contains(handle)))
            .map(|(source, _)| source)
            .collect()
    }

    /// `(key, top edge in document px)` of the anchor box in the newest
    /// layout, for the compositor's own anchoring.
    pub(crate) fn scroll_anchor_hint(&self, anchor: &PageScrollAnchor) -> Option<(u64, f32)> {
        let document = self.document_runtime.document_handle();
        self._context_host
            .borrow()
            .with_latest_layout_tree_for_document(document, |tree| {
                let top = tree.viewport_top_for_source(anchor.anchor.source)?;
                Some((aries_layout::paint_layer_key(&anchor.anchor.source), top + tree.viewport_scroll.y))
            })
            .flatten()
    }

    /// Scroll anchoring for the root scroller. Call after a layout was
    /// published. When the anchor box moved in the viewport while the scroll
    /// offset stayed put, the root scrolls by the difference, so what the
    /// reader looks at does not jump. Then a new anchor is chosen for the next
    /// layout. `suppress` skips the adjustment (the compositor is scrolling,
    /// and a page-side offset would fight its newer one) but still reselects.
    /// Returns true when the offset changed.
    pub(crate) fn apply_scroll_anchoring(
        &mut self,
        state: &mut Option<PageScrollAnchor>,
        suppress: bool,
    ) -> Result<bool> {
        let document = self.document_runtime.document_handle();
        let (root, scroll_left, scroll_top) = {
            let host = self._context_host.borrow();
            let dom = host.dom_host();
            let Some(root) = dom.document_element_handle() else { return Ok(false) };
            let (left, top) = dom
                .node(root)
                .and_then(|node| node.as_element())
                .map_or((0.0, 0.0), |element| (element.scroll_left(), element.scroll_top()));
            (root, left, top)
        };
        let previous = state.take();
        let excluded = previous.as_ref().map(|prev| prev.excluded.clone()).unwrap_or_default();
        let found = self
            ._context_host
            .borrow()
            .with_latest_layout_tree_for_document(document, |tree| {
                let height = tree.viewport.css_height as f32;
                let delta = previous
                    .clone()
                    .filter(|prev| !suppress && (prev.scroll_top - scroll_top).abs() < 0.01)
                    .and_then(|prev| {
                        let top = tree.viewport_top_for_source(prev.anchor.source)?;
                        prev.anchor.adjustment(top, height)
                    });
                // An anchor that still exists at the same offset stays, so
                // an idle animated page costs no hit tests per frame.
                let kept = previous.clone().filter(|prev| {
                    delta.is_none()
                        && !excluded.contains(&prev.anchor.source)
                        && (prev.scroll_top - scroll_top).abs() < 0.01
                        && tree.viewport_top_for_source(prev.anchor.source).is_some()
                });
                // Content at the very top has nothing above it to shift it.
                let candidates = (kept.is_none() && (scroll_top > 0.0 || delta.is_some()))
                    .then(|| tree.scroll_anchor_candidates(|source| !excluded.contains(&source)));
                (delta, kept.map(|prev| prev.anchor), candidates, height)
            });
        // Style is read after the layout borrow ends: `overflow-anchor: none`
        // on a box or any ancestor takes it out of anchor selection.
        let found = found.map(|(delta, kept, candidates, height)| {
            let next = kept.or_else(|| {
                let candidates = candidates?;
                let blocked = self.overflow_anchor_none_sources(candidates.iter().map(|c| c.source));
                let allowed: Vec<_> = candidates.into_iter().filter(|c| !blocked.contains(&c.source)).collect();
                aries_layout::ScrollAnchor::select(&allowed, height)
            });
            (delta, next)
        });
        let Some((delta, next)) = found else { return Ok(false) };
        match delta {
            Some(delta) => {
                // The adjusted layout is not published yet: pick the anchor
                // again from the next one.
                let target = (scroll_top + f64::from(delta)).max(0.0);
                let result = self.with_default_context_scope(|scope, runtime_ptr| {
                    Ok(crate::native_bridge::element::apply_compositor_root_scroll(
                        scope,
                        runtime_ptr,
                        root,
                        scroll_left,
                        target,
                    ))
                });
                self.finish_input_event_dispatch_turn(result)
            }
            None => {
                *state = next.map(|anchor| PageScrollAnchor { anchor, scroll_top, excluded });
                Ok(false)
            }
        }
    }

    pub(crate) fn compositor_page_facts(
        &self,
        scroll: (f64, f64),
        editing: bool,
    ) -> CompositorPageFacts {
        let targets = self
            .document_runtime
            .cancelable_listener_targets(&SCROLL_CANCELING_EVENTS);
        let key_targets = self.document_runtime.cancelable_listener_targets(&KEY_EVENTS);
        let document = self.document_runtime.document_handle();
        let host = self._context_host.borrow();
        let dom = host.dom_host();
        let root = dom.document_element_handle();
        let body = dom.document_body_handle();
        let mut facts = CompositorPageFacts {
            keyboard_scroll: !editing && key_targets.is_empty(),
            ..CompositorPageFacts::default()
        };
        facts.scroll_locked = dom
            .active_modal_dialog_for_document(document)
            .is_some();
        for target in targets {
            let handle = match target {
                EventTargetHandle::Node(handle) => handle,
                EventTargetHandle::Window | EventTargetHandle::ChildWindow(_) => {
                    facts.blocks_whole_page = true;
                    continue;
                }
            };
            if handle == document || Some(handle) == root || Some(handle) == body {
                facts.blocks_whole_page = true;
                continue;
            }
            // A listener in another document (a frame) is reached through
            // its frame element, which the page owns anyway.
            if dom.owner_document_handle(handle) != Some(document) {
                continue;
            }
            let quads = host
                .with_latest_layout_tree_for_document(document, |tree| {
                    tree.client_rects_for_source(handle)
                })
                .unwrap_or_default();
            for quad in quads {
                let rect = quad.bounding_rect();
                facts.blocking_wheel.push([
                    rect.x + scroll.0 as f32,
                    rect.y + scroll.1 as f32,
                    rect.width,
                    rect.height,
                ]);
            }
        }
        facts
    }

    /// Transform and opacity animations the compositor can run on boxes that
    /// have a compositor layer (`sizes`: layer key to border-box size): CSS
    /// animations and transitions from the style engine, and Web Animations
    /// from the script runtime.
    #[cfg(feature = "aries")]
    pub(crate) fn compositor_animations(
        &mut self,
        sizes: &std::collections::HashMap<u64, (f32, f32)>,
    ) -> Vec<crate::RendererCompositorAnimation> {
        if sizes.is_empty() {
            return Vec::new();
        }
        let mut animations = self._context_host.borrow().compositor_css_animations(sizes);
        animations.extend(self.compositor_web_animations(sizes));
        animations
    }

    /// Web Animations of `transform` and `opacity` on layered boxes, sampled
    /// by the script runtime (only when it is installed in the main realm).
    #[cfg(feature = "aries")]
    fn compositor_web_animations(
        &mut self,
        sizes: &std::collections::HashMap<u64, (f32, f32)>,
    ) -> Vec<crate::RendererCompositorAnimation> {
        use crate::{RendererCompositorAnimation, RendererCompositorProperty, RendererCompositorValue};
        let sampled = self
            .with_current_main_world_scope(|scope, _| {
                Ok(crate::context_bootstrap::compositor_web_animations(scope))
            })
            .ok()
            .flatten()
            .unwrap_or_default();
        let mut out = Vec::new();
        for animation in sampled {
            let layer_key = aries_layout::paint_layer_key(&animation.target);
            let Some(&size) = sizes.get(&layer_key) else {
                continue;
            };
            let samples: Vec<(f32, RendererCompositorValue)> = if animation.opacity {
                animation
                    .samples
                    .iter()
                    .filter_map(|(at, value)| {
                        let opacity = *value.first()? as f32;
                        Some((*at, RendererCompositorValue::Opacity(opacity.clamp(0.0, 1.0))))
                    })
                    .collect()
            } else {
                let matrices: Vec<[f64; 6]> = animation
                    .samples
                    .iter()
                    .filter_map(|(_, value)| <[f64; 6]>::try_from(value.as_slice()).ok())
                    .collect();
                if matrices.len() != animation.samples.len() {
                    continue;
                }
                let Some(resolved) = self._context_host.borrow().compositor_matrix_transforms(
                    animation.target,
                    &matrices,
                    size,
                ) else {
                    continue;
                };
                animation
                    .samples
                    .iter()
                    .zip(resolved)
                    .map(|((at, _), transform)| (*at, RendererCompositorValue::Transform(transform)))
                    .collect()
            };
            if samples.len() < 2 {
                continue;
            }
            let id = {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                ("web-animation", animation.seq, animation.opacity).hash(&mut hasher);
                hasher.finish()
            };
            out.push(RendererCompositorAnimation {
                id,
                layer_key,
                property: if animation.opacity {
                    RendererCompositorProperty::Opacity
                } else {
                    RendererCompositorProperty::Transform
                },
                samples,
                duration: animation.duration,
                delay: animation.delay,
                end_delay: animation.end_delay,
                iterations: animation.iterations,
                iteration_start: animation.iteration_start,
                direction: animation.direction,
                fill: animation.fill,
                playback_rate: animation.rate,
                current_time: animation.current_time,
                paused: animation.paused,
                composite: animation.composite,
                order: 1000 + animation.order,
                timeline: animation.timeline.map(|(scroller, vertical, start, end, scale)| {
                    crate::RendererCompositorTimeline {
                        scroller: scroller.map_or(0, |handle| aries_layout::paint_layer_key(&handle)),
                        vertical,
                        start,
                        end,
                        scale,
                    }
                }),
            });
        }
        out
    }

    /// Applies the offset of an inner scroll container the compositor
    /// scrolled (`key` is its layer key): `scroll` fires on the element.
    pub(crate) fn apply_compositor_node_scroll(&mut self, key: u64, x: f64, y: f64) -> Result<bool> {
        let document = self.document_runtime.document_handle();
        let handle = self
            ._context_host
            .borrow()
            .with_latest_layout_tree_for_document(document, |tree| {
                tree.scroll_offset_sources()
                    .into_iter()
                    .find(|source| aries_layout::paint_layer_key(source) == key)
            })
            .flatten();
        let Some(handle) = handle else {
            return Ok(false);
        };
        let result = self.with_default_context_scope(|scope, runtime_ptr| {
            Ok(crate::native_bridge::element::apply_compositor_node_scroll(scope, runtime_ptr, handle, x, y))
        });
        self.finish_input_event_dispatch_turn(result)
    }

    /// Applies a root scroll offset the compositor already shows: the DOM
    /// offset changes, `scroll` is queued and scroll-linked effects run.
    pub(crate) fn apply_compositor_root_scroll(&mut self, x: f64, y: f64) -> Result<bool> {
        let Some(root) = self._context_host.borrow().dom_host().document_element_handle() else {
            return Ok(false);
        };
        let result = self.with_default_context_scope(|scope, runtime_ptr| {
            Ok(crate::native_bridge::element::apply_compositor_root_scroll(
                scope,
                runtime_ptr,
                root,
                x,
                y,
            ))
        });
        self.finish_input_event_dispatch_turn(result)
    }
}
