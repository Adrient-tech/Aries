//! Split view in the window: two tabs side by side.
//!
//! `split_view.rs` holds the pair and the layout. This file connects it to
//! the window:
//!
//! * The window has two page surfaces. `BrowserWindow::surface` shows the
//!   left tab, `split_surface` the right one. Outside a split the first
//!   surface shows the active tab and the second one is unbound.
//! * The active tab is the tab of the focused side. A click on a side makes
//!   it the active tab (`SurfaceEvent::Pressed`), so the address bar, find
//!   bar, zoom, shortcuts and the AI panel always work on the side in use.
//! * A split is kept while its two tabs live. Selecting another tab shows
//!   that tab alone; selecting one of the two shows the split again.
//! * Start: the "Split view" command, the tab menu, the page command
//!   `tabs_split`, or dragging a tab onto the page (left half: the tab goes
//!   left, right half: right). Close and swap: command, tab menu, page
//!   command `tabs_unsplit`. The divider is dragged to resize.

use gpui::{AnyElement, AppContext as _, Context, Entity, Window};

use super::{
    BrowserWindow, TabId,
    split_view::{self, SplitView},
};
use crate::{palette::Palette, surface::{AriesSurface, SurfaceEvent}};

impl BrowserWindow {
    /// True while the split is on screen: the active tab is one of its two.
    pub(super) fn split_showing(&self) -> bool {
        self.split_surface.is_some()
            && self.split.as_ref().is_some_and(|split| split.contains(self.active))
    }

    /// The surface that shows `tab` right now, if any.
    pub(super) fn surface_for(&self, tab: TabId) -> Option<Entity<AriesSurface>> {
        if self.main_bound == Some(tab) {
            Some(self.surface.clone())
        } else if self.side_bound == Some(tab) {
            self.split_surface.clone()
        } else {
            None
        }
    }

    /// The surface of the active tab (the focused side of a split).
    pub(super) fn active_surface(&self) -> Entity<AriesSurface> {
        self.surface_for(self.active).unwrap_or_else(|| self.surface.clone())
    }

    /// Points the surfaces at the tabs they must show. The right surface goes
    /// first: a tab that moves from one surface to the other is told it is
    /// hidden by the surface it leaves, then shown by the one it joins.
    pub(super) fn bind_surfaces(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let showing = if self.split_showing() { self.split.clone() } else { None };
        let (main_tab, side_tab) = match &showing {
            Some(split) => (split.left, Some(split.right)),
            None => (self.active, None),
        };
        if self.side_bound != side_tab
            && let Some(side) = self.split_surface.clone()
        {
            let tab = side_tab.and_then(|id| self.tabs.iter().find(|tab| tab.id == id));
            side.update(cx, |surface, cx| {
                surface.select_tab(
                    tab.and_then(|tab| tab.connection.as_ref()),
                    tab.map_or(1., |tab| tab.zoom),
                    tab.and_then(|tab| tab.state.document),
                    window,
                    cx,
                )
            });
            self.side_bound = side_tab;
        }
        if self.main_bound != Some(main_tab) {
            let tab = self.tabs.iter().find(|tab| tab.id == main_tab);
            self.surface.update(cx, |surface, cx| {
                surface.select_tab(
                    tab.and_then(|tab| tab.connection.as_ref()),
                    tab.map_or(1., |tab| tab.zoom),
                    tab.and_then(|tab| tab.state.document),
                    window,
                    cx,
                )
            });
            self.main_bound = Some(main_tab);
        }
    }

    /// A tab that can sit in a split: a page tab, not the downloads list and
    /// not an extension's background page.
    fn can_split(&self, id: TabId) -> bool {
        self.tabs
            .iter()
            .any(|tab| tab.id == id && tab.connection.is_some() && !tab.hidden)
    }

    /// Creates the right-hand surface the first time a split starts.
    fn ensure_split_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<AriesSurface> {
        if let Some(surface) = self.split_surface.clone() {
            return surface;
        }
        let surface = cx.new(|cx| AriesSurface::new(window, cx));
        self.split_events = Some(cx.subscribe_in(
            &surface,
            window,
            |browser, source, event: &SurfaceEvent, window, cx| {
                browser.surface_event(source, event, window, cx)
            },
        ));
        self.split_surface = Some(surface.clone());
        surface
    }

    /// Shows `left` and `right` side by side. The active tab stays active
    /// when it is one of them, otherwise `right` becomes active.
    pub(super) fn split_pair(&mut self, left: TabId, right: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if left == right || !self.can_split(left) || !self.can_split(right) {
            return;
        }
        self.ensure_split_surface(window, cx);
        let keep = if self.active == left || self.active == right { self.active } else { right };
        let mut split = SplitView::new(left, right);
        split.focus_tab(keep);
        self.split = Some(split);
        self.popup = None;
        self.tab_menu = None;
        if self.active != keep {
            // Not in the pair yet: select it, which binds the surfaces.
            self.select_tab(keep, window, cx);
        } else {
            self.bind_surfaces(window, cx);
            self.focus_page(window, cx);
        }
        cx.notify();
    }

    /// Splits the active tab with `other`, which goes to the right or left.
    pub(super) fn split_open(&mut self, other: TabId, other_on_right: bool, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active;
        if other == active {
            return;
        }
        if other_on_right {
            self.split_pair(active, other, window, cx);
        } else {
            self.split_pair(other, active, window, cx);
        }
    }

    /// The "Split view" command: closes a split on screen, else opens a new
    /// tab on the right of the active one.
    pub(super) fn split_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.split_showing() {
            self.split_close(window, cx);
            return;
        }
        let previous = self.active;
        if !self.can_split(previous) {
            return;
        }
        self.add_tab(None, window, cx);
        let new = self.active;
        if new != previous {
            self.split_pair(previous, new, window, cx);
        }
    }

    /// Ends the split. Both tabs stay open; the active one fills the window.
    pub(super) fn split_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.split.take().is_none() {
            return;
        }
        self.bind_surfaces(window, cx);
        self.focus_page(window, cx);
        cx.notify();
    }

    /// Swaps the two sides. The surfaces change roles, so no page repaints.
    pub(super) fn split_swap(&mut self, cx: &mut Context<Self>) {
        let (Some(split), Some(side)) = (self.split.as_mut(), self.split_surface.as_mut()) else {
            return;
        };
        if !split.contains(self.active) {
            return;
        }
        split.swap();
        std::mem::swap(&mut self.surface, side);
        std::mem::swap(&mut self.main_bound, &mut self.side_bound);
        cx.notify();
    }

    /// A tab dropped on the page: it joins the active tab in a split, on the
    /// half of the window where it was dropped.
    pub(super) fn split_drop(&mut self, tab: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if tab == self.active {
            return;
        }
        let right = window.mouse_position().x > window.viewport_size().width / 2.0;
        self.split_open(tab, right, window, cx);
    }

    /// The tab a surface of this window shows.
    fn tab_of_surface(&self, source: &Entity<AriesSurface>) -> Option<TabId> {
        if *source == self.surface {
            self.main_bound
        } else if self.split_surface.as_ref() == Some(source) {
            self.side_bound
        } else {
            None
        }
    }

    /// Events from either surface.
    pub(super) fn surface_event(
        &mut self,
        source: &Entity<AriesSurface>,
        event: &SurfaceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SurfaceEvent::ContextMenu { position, target } => {
                let position = *position;
                self.popup = None;
                let Some(target) = target.borrow_mut().take() else {
                    return;
                };
                cx.spawn_in(window, async move |view, cx| {
                    let found = target.await.unwrap_or_default();
                    let _ = cx.update(|_, cx| {
                        view.update(cx, |browser, cx| {
                            browser.context_menu = Some((position, found));
                            cx.notify();
                        })
                    });
                })
                .detach();
            }
            // A click on a side of the split makes its tab the active one.
            SurfaceEvent::Pressed => {
                if !self.split_showing() {
                    return;
                }
                if let Some(tab) = self.tab_of_surface(source)
                    && tab != self.active
                {
                    self.select_tab(tab, window, cx);
                }
            }
        }
    }

    /// The two sides and the divider, for `render`.
    pub(super) fn split_layout(&self, colors: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let split = self.split.as_ref()?;
        let right = self.split_surface.as_ref()?;
        Some(split_view::layout(
            split,
            &self.surface,
            right,
            colors,
            cx,
            |view: &mut BrowserWindow, ratio, cx| {
                if let Some(split) = view.split.as_mut() {
                    split.set_ratio(ratio);
                }
                cx.notify();
            },
        ))
    }

    /// A tab leaves the split when it closes. Returns the partner, which
    /// should take over as the active tab.
    pub(super) fn split_tab_closed(&mut self, id: TabId) -> Option<TabId> {
        let partner = self.split.as_ref().and_then(|split| split.partner(id));
        if self.split.as_ref().is_some_and(|split| split.contains(id)) {
            self.split = None;
        }
        partner
    }
}
