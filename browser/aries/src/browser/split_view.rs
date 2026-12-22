//! Split view: two tabs side by side with a draggable divider.
//!
//! This file holds the state ([`SplitView`]) and the layout ([`layout`]). Which tabs are split is decided by the library
//! commands (`tabs_split` / `tabs_unsplit`, W11); the window calls
//! [`SplitView::new`] / drops the value when they change. Each side needs its
//! own `AriesSurface`, bound to its tab with `select_tab` the same way the
//! window binds the single surface today.
//!
//! The left side is the window's normal surface; the right side is a second
//! surface entity the window creates when a split starts.

use gpui::{
    AnyElement, Context, DragMoveEvent, Entity, IntoElement, Render, Window, div, prelude::*, px,
    relative,
};

use crate::{palette::Palette, surface::AriesSurface};

/// Narrowest a side may get, as a share of the window.
const MIN_SHARE: f32 = 0.2;
/// Width of the divider's grab area in logical pixels.
const DIVIDER: f32 = 6.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Two tabs shown together.
#[derive(Clone, Debug)]
pub struct SplitView {
    pub left: u64,
    pub right: u64,
    /// Share of the width the left side takes, `MIN_SHARE..=1-MIN_SHARE`.
    pub ratio: f32,
    /// The side that has keyboard focus and the address field.
    pub focus: Side,
}

impl SplitView {
    pub fn new(left: u64, right: u64) -> Self {
        Self { left, right, ratio: 0.5, focus: Side::Right }
    }

    /// The tab of the focused side.
    pub fn focused_tab(&self) -> u64 {
        match self.focus {
            Side::Left => self.left,
            Side::Right => self.right,
        }
    }

    pub fn contains(&self, tab: u64) -> bool {
        self.left == tab || self.right == tab
    }

    /// The tab beside `tab`, if `tab` is part of the split.
    pub fn partner(&self, tab: u64) -> Option<u64> {
        if tab == self.left {
            Some(self.right)
        } else if tab == self.right {
            Some(self.left)
        } else {
            None
        }
    }

    pub fn swap(&mut self) {
        std::mem::swap(&mut self.left, &mut self.right);
        self.ratio = 1. - self.ratio;
        self.focus = match self.focus {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
    }

    /// Sets the share of the left side, kept inside the limits.
    pub fn set_ratio(&mut self, ratio: f32) {
        self.ratio = ratio.clamp(MIN_SHARE, 1. - MIN_SHARE);
    }

    /// Focus the side that has `tab`.
    pub fn focus_tab(&mut self, tab: u64) {
        if tab == self.left {
            self.focus = Side::Left;
        } else if tab == self.right {
            self.focus = Side::Right;
        }
    }
}

/// Drag payload of the divider.
pub struct SplitResize;

impl Render for SplitResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The divider between the two sides.
pub fn divider(colors: Palette) -> AnyElement {
    div()
        .id("split-divider")
        .w(px(DIVIDER))
        .h_full()
        .flex_shrink_0()
        .cursor_col_resize()
        .bg(colors.border)
        .hover_style(move |style| style.bg(colors.border_strong))
        .on_drag(SplitResize, |_, _, _, cx| cx.new(|_| SplitResize))
        .into_any_element()
}

/// Lays out the split. The root handles the divider drag itself and calls
/// `on_ratio` with the new share of the left side (store it with
/// [`SplitView::set_ratio`] and `cx.notify()`).
pub fn layout<T: 'static>(
    split: &SplitView,
    left: &Entity<AriesSurface>,
    right: &Entity<AriesSurface>,
    colors: Palette,
    cx: &mut Context<T>,
    on_ratio: impl Fn(&mut T, f32, &mut Context<T>) + 'static,
) -> AnyElement {
    let side = |surface: &Entity<AriesSurface>, share: f32, focused: bool| {
        div()
            .relative()
            .h_full()
            .min_w_0()
            .overflow_hidden()
            .w(relative(share))
            .border_1()
            .border_color(if focused { colors.accent } else { colors.off })
            .rounded(px(crate::palette::radius::CONTENT))
            .child(surface.clone())
    };
    div()
        .flex()
        .size_full()
        .min_w_0()
        .on_drag_move(cx.listener(move |view, event: &DragMoveEvent<SplitResize>, _, cx| {
            let width = f32::from(event.bounds.size.width);
            if width > 0. {
                let ratio = (f32::from(event.event.position.x) - f32::from(event.bounds.origin.x)) / width;
                on_ratio(view, ratio, cx);
            }
        }))
        .child(side(left, split.ratio, split.focus == Side::Left))
        .child(divider(colors))
        .child(side(right, 1. - split.ratio, split.focus == Side::Right))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divider_stays_inside_the_limits() {
        let mut split = SplitView::new(1, 2);
        split.set_ratio(0.);
        assert_eq!(split.ratio, MIN_SHARE);
        split.set_ratio(5.);
        assert_eq!(split.ratio, 1. - MIN_SHARE);
        split.set_ratio(0.5);
        assert!((split.ratio - 0.5).abs() < 1e-6);
    }

    #[test]
    fn partner_and_swap() {
        let mut split = SplitView::new(1, 2);
        assert_eq!(split.partner(1), Some(2));
        assert_eq!(split.partner(3), None);
        split.swap();
        assert_eq!((split.left, split.right), (2, 1));
    }
}
