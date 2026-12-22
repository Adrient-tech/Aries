//! Scroll anchoring (CSS Scroll Anchoring, `overflow-anchor`).
//!
//! When content above the viewport changes size (an image or ad loads, a
//! font swaps, a banner is inserted), the content the reader looks at moves
//! down the screen. Anchoring picks one box that is on screen before the
//! layout, remembers where it sat in the viewport, and after the layout asks
//! for the scroll offset change that puts it back. The page applies the
//! change as a scroll request, so the compositor and the page end up with the
//! same offset.
//!
//! This module only holds the choice and the arithmetic. It reads positions
//! in viewport space (what `client_rects_for_source` answers, scroll offset
//! already applied) and never touches style or the DOM: the caller says which
//! sources are excluded (`overflow-anchor: none`, `position: fixed/absolute`
//! without an in-flow parent, nodes in a scroller being scrolled by the user).

use std::{fmt::Debug, hash::Hash};

use crate::layout_tree::FrozenLayoutTree;

/// Movement below this many CSS pixels is ignored, so layout rounding noise
/// never turns into scrolling.
const MIN_ADJUSTMENT: f32 = 0.5;
/// An adjustment larger than this many viewport heights is dropped: the page
/// did not just reflow, it replaced its content.
const MAX_VIEWPORT_FRACTION: f32 = 8.0;

/// A box that may become the anchor, in viewport space.
#[derive(Clone, Copy, Debug)]
pub struct ScrollAnchorCandidate<N> {
    pub source: N,
    pub top: f32,
    pub bottom: f32,
}

/// The chosen anchor and where its top edge sat in the viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollAnchor<N> {
    pub source: N,
    pub viewport_top: f32,
}

impl<N: Copy> ScrollAnchor<N> {
    /// Picks the anchor. `candidates` come in document (pre-)order. The first
    /// box whose top edge is inside the viewport wins: it is the highest
    /// visible content, so changes above it are the ones that move it. A box
    /// that starts above the viewport but reaches into it is the fallback.
    pub fn select(candidates: &[ScrollAnchorCandidate<N>], viewport_height: f32) -> Option<Self> {
        let fully = candidates
            .iter()
            .find(|c| c.top >= 0.0 && c.top < viewport_height && c.bottom > c.top);
        let partly = || candidates.iter().find(|c| c.top < 0.0 && c.bottom > 0.0);
        fully.or_else(partly).map(|c| Self { source: c.source, viewport_top: c.top })
    }

    /// Scroll offset change (CSS px, positive = scroll down) that keeps the
    /// anchor where it was, given its viewport top after layout. `None` when
    /// the move is too small or too large to be a reflow.
    pub fn adjustment(&self, new_viewport_top: f32, viewport_height: f32) -> Option<f32> {
        let delta = new_viewport_top - self.viewport_top;
        if !delta.is_finite() || delta.abs() < MIN_ADJUSTMENT {
            return None;
        }
        (delta.abs() <= viewport_height.max(1.0) * MAX_VIEWPORT_FRACTION).then_some(delta)
    }
}

impl<N> FrozenLayoutTree<N>
where
    N: Copy + Debug + Eq + Hash,
{
    /// Top edge in viewport space of a source's first fragment.
    pub fn viewport_top_for_source(&self, source: N) -> Option<f32> {
        self.client_rects_for_source(source)
            .first()
            .map(|quad| quad.points.iter().map(|p| p.y).fold(f32::INFINITY, f32::min))
            .filter(|top| top.is_finite())
    }

    /// Whether `source` sits inside `ancestor`'s box (not the box itself).
    fn scroll_anchor_within(&self, source: N, ancestor: N) -> bool {
        let Some((tree, layout_box)) = self.principal_box_for_source(source) else { return false };
        let mut geometry: &crate::LayoutBoxGeometry = layout_box;
        for _ in 0..4096 {
            let Some(id) = geometry.structural_parent else { return false };
            if tree
                .boxes
                .get(id.index())
                .is_some_and(|parent| parent.geometry_source == Some(ancestor) || parent.principal_source == Some(ancestor))
            {
                return true;
            }
            let Some(parent) = tree.box_geometry(id) else { return false };
            geometry = parent;
        }
        false
    }

    /// Anchor candidates inside one scroll container: boxes found by hit
    /// testing near the top of the container, tops and bottoms relative to the
    /// container's top edge. Also returns the container's top edge in viewport
    /// space and its height.
    pub fn scroll_anchor_candidates_in(
        &self,
        scroller: N,
        allowed: impl Fn(N) -> bool,
    ) -> Option<(Vec<ScrollAnchorCandidate<N>>, f32, f32)> {
        let rect = self.client_rects_for_source(scroller).into_iter().next()?;
        let xs = rect.points.iter().map(|p| p.x);
        let ys = rect.points.iter().map(|p| p.y);
        let left = xs.clone().fold(f32::INFINITY, f32::min);
        let right = xs.fold(f32::NEG_INFINITY, f32::max);
        let top = ys.clone().fold(f32::INFINITY, f32::min);
        let bottom = ys.fold(f32::NEG_INFINITY, f32::max);
        let (width, height) = (right - left, bottom - top);
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
            return None;
        }
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for fx in [0.5_f32, 0.25, 0.75] {
            for dy in [2.0_f32, 24.0, 64.0, 128.0, 256.0] {
                if dy >= height {
                    continue;
                }
                let point = crate::LayoutPoint::new(left + width * fx, top + dy);
                let Some(hit) = self.hit_test(point, true) else { continue };
                if hit.source == scroller
                    || !seen.insert(hit.source)
                    || !allowed(hit.source)
                    || self.scroll_anchor_blocked(hit.source)
                    || !self.scroll_anchor_within(hit.source, scroller)
                {
                    continue;
                }
                let Some(quad) = self.client_rects_for_source(hit.source).into_iter().next() else { continue };
                let box_top = quad.points.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
                let box_bottom = quad.points.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
                if box_top.is_finite() && box_bottom.is_finite() && box_bottom > box_top {
                    out.push(ScrollAnchorCandidate { source: hit.source, top: box_top - top, bottom: box_bottom - top });
                }
            }
        }
        out.sort_by(|a, b| a.top.total_cmp(&b.top));
        Some((out, top, height))
    }

    /// A box that is fixed or sticky, or sits inside one, stays on screen
    /// while the page scrolls and so cannot hold the reader's place.
    fn scroll_anchor_blocked(&self, source: N) -> bool {
        use crate::LayoutPosition;
        let Some((tree, layout_box)) = self.principal_box_for_source(source) else { return true };
        let mut geometry: &crate::LayoutBoxGeometry = layout_box;
        for _ in 0..4096 {
            if matches!(geometry.position, LayoutPosition::Fixed | LayoutPosition::Sticky) {
                return true;
            }
            match geometry.structural_parent.and_then(|id| tree.box_geometry(id)) {
                Some(parent) => geometry = parent,
                None => return false,
            }
        }
        true
    }

    /// Candidates for anchor selection, found by hit testing a few points
    /// near the top of the viewport (a handful of tests instead of walking
    /// every box), ordered by top edge. `allowed` rejects sources that must
    /// not anchor (`overflow-anchor: none`, fixed or sticky boxes).
    pub fn scroll_anchor_candidates(
        &self,
        allowed: impl Fn(N) -> bool,
    ) -> Vec<ScrollAnchorCandidate<N>> {
        let (viewport_width, viewport_height) = (self.viewport.css_width as f32, self.viewport.css_height as f32);
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for fx in [0.5_f32, 0.25, 0.75] {
            for y in [2.0_f32, 24.0, 64.0, 128.0, 256.0] {
                if y >= viewport_height {
                    continue;
                }
                let point = crate::LayoutPoint::new(viewport_width * fx, y);
                let Some(hit) = self.hit_test(point, true) else { continue };
                if !seen.insert(hit.source) || !allowed(hit.source) || self.scroll_anchor_blocked(hit.source) {
                    continue;
                }
                let Some(quad) = self.client_rects_for_source(hit.source).into_iter().next() else { continue };
                let top = quad.points.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
                let bottom = quad.points.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
                if top.is_finite() && bottom.is_finite() && bottom > top {
                    out.push(ScrollAnchorCandidate { source: hit.source, top, bottom });
                }
            }
        }
        out.sort_by(|a, b| a.top.total_cmp(&b.top));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(source: u32, top: f32, bottom: f32) -> ScrollAnchorCandidate<u32> {
        ScrollAnchorCandidate { source, top, bottom }
    }

    #[test]
    fn first_box_in_the_viewport_is_the_anchor() {
        let anchor = ScrollAnchor::select(&[c(1, -50.0, 40.0), c(2, 10.0, 60.0), c(3, 70.0, 90.0)], 600.0).unwrap();
        assert_eq!(anchor.source, 2);
        assert_eq!(anchor.viewport_top, 10.0);
    }

    #[test]
    fn a_box_crossing_the_top_edge_is_the_fallback() {
        let anchor = ScrollAnchor::select(&[c(1, -50.0, 40.0)], 600.0).unwrap();
        assert_eq!(anchor.source, 1);
    }

    #[test]
    fn adjustment_follows_the_anchor_and_ignores_noise() {
        let anchor = ScrollAnchor { source: 1u32, viewport_top: 100.0 };
        assert_eq!(anchor.adjustment(180.0, 600.0), Some(80.0));
        assert_eq!(anchor.adjustment(100.2, 600.0), None);
        assert_eq!(anchor.adjustment(100.0 + 600.0 * 9.0, 600.0), None);
    }
}
