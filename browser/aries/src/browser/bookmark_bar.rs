//! Bookmark bar, star button and the star popover (W11).
//!
//! Look follows the upstream UI's chrome: flat 28 px items on the toolbar tone, a
//! lit plate on hover, sheets in the float tone. The bookmarks come from the
//! `aries-stores` crate through `page_commands::library::store`.

use gpui::{Context, MouseButton, MouseDownEvent, div, point, prelude::*, px};

use super::{
    BrowserWindow,
    library::shareable_url,
    tab_groups::{Sheet, read_profile},
    tab_strip::STRIP_HEIGHT,
    toolbar::TOOLBAR_HEIGHT,
};
use crate::{
    icons::{Icon, glyph},
    palette::{Palette, radius, text},
    ui::{button, chip, menu_item, menu_panel, pop_in, separator},
};

/// Height of the bookmark bar.
pub(super) const BAR_HEIGHT: f32 = 30.;

impl BrowserWindow {
    /// The bar under the toolbar. `None` while hidden or empty, so it takes
    /// no room until there is something to show.
    pub(super) fn bookmark_bar(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !read_profile(|profile| profile.bar) {
            return None;
        }
        let items = self.bar_items();
        if items.is_empty() {
            return None;
        }
        let mut bar = div()
            .id("bookmark-bar")
            .flex()
            .items_center()
            .gap(px(2.))
            .h(px(BAR_HEIGHT))
            .px(px(8.))
            .flex_shrink_0()
            .bg(colors.toolbar)
            .border_b_1()
            .border_color(colors.border)
            .text_size(px(text::LABEL))
            .text_color(colors.label)
            .overflow_hidden();
        for item in items {
            let id = item.id;
            let title: gpui::SharedString = if item.title.is_empty() {
                item.url.clone().unwrap_or_default().into()
            } else {
                item.title.clone().into()
            };
            let entry = div()
                .id(("bookmark", id as usize))
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(24.))
                .px(px(8.))
                .max_w(px(180.))
                .flex_shrink_0()
                .rounded(px(radius::CONTROL_COMPACT))
                .cursor_pointer()
                .bg(colors.off)
                .hover_style(move |style| style.bg(colors.hover))
                .child(glyph(
                    if item.url.is_some() { Icon::Globe } else { Icon::Folder },
                    colors.muted,
                ))
                .child(div().min_w_0().truncate().child(title));
            let entry = match item.url.clone() {
                Some(url) => {
                    let middle = url.clone();
                    entry
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.open_address(&url, window, cx);
                        }))
                        .on_mouse_up(
                            MouseButton::Middle,
                            cx.listener(move |view, _, window, cx| {
                                view.add_tab(Some(middle.clone()), window, cx);
                            }),
                        )
                }
                None => entry.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                        view.popup = None;
                        if matches!(view.org.sheet, Sheet::BarFolder(open, _) if open == id) {
                            view.org.sheet = Sheet::None;
                        } else {
                            view.load_folder(id);
                            let left = event.position.x - px(12.);
                            view.org.sheet = Sheet::BarFolder(id, point(left, px(0.)));
                        }
                        cx.notify();
                    }),
                ),
            };
            bar = bar.child(entry);
        }
        bar = bar.child(div().flex_1()).child(
            div()
                .id("bookmarks-manage")
                .h(px(24.))
                .px(px(8.))
                .flex()
                .items_center()
                .flex_shrink_0()
                .rounded(px(radius::CONTROL_COMPACT))
                .cursor_pointer()
                .text_color(colors.muted)
                .hover_style(move |style| style.bg(colors.hover))
                .child("All bookmarks")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.add_tab(Some("aries://bookmarks/".into()), window, cx);
                })),
        );
        Some(bar.into_any_element())
    }

    /// The folder dropdown of a bar item.
    pub(super) fn bar_folder_sheet(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let Sheet::BarFolder(_, at) = self.org.sheet else {
            return None;
        };
        let items = self.org.folder_items.borrow().clone();
        let mut panel = menu_panel("bar-folder", colors)
            .left(at.x)
            .top(px(STRIP_HEIGHT + TOOLBAR_HEIGHT + BAR_HEIGHT))
            .w(px(260.))
            .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                view.org.sheet = Sheet::None;
                cx.notify();
            }));
        if items.is_empty() {
            panel = panel.child(
                div()
                    .px(px(8.))
                    .py(px(6.))
                    .text_color(colors.faint)
                    .child("This folder is empty"),
            );
        }
        for item in items {
            let Some(url) = item.url.clone() else {
                panel = panel.child(menu_item(
                    ("bar-folder-item", item.id as usize),
                    Some(Icon::Folder),
                    item.title.clone(),
                    None,
                    colors,
                ));
                continue;
            };
            let label = if item.title.is_empty() { url.clone() } else { item.title.clone() };
            panel = panel.child(
                menu_item(("bar-folder-item", item.id as usize), Some(Icon::Globe), label, None, colors)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.org.sheet = Sheet::None;
                        view.open_address(&url, window, cx);
                    })),
            );
        }
        Some(pop_in(panel, "bar-folder-in").into_any_element())
    }

    /// The star button for the toolbar (the upstream UI's bookmark star). It shows
    /// the accent color while the page is bookmarked.
    pub(super) fn star_button(&self, colors: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let filled = self.star_filled();
        let usable = self.current().and_then(shareable_url).is_some_and(|url| {
            url.starts_with("http://") || url.starts_with("https://")
        });
        let mut star = button("star", "Bookmark this page", usable, colors).child(glyph(
            Icon::Star,
            if filled { colors.accent } else if usable { colors.label } else { colors.faint },
        ));
        if filled {
            star = star.bg(colors.row_active);
        }
        if usable {
            star = star.on_click(cx.listener(|view, _, window, cx| view.toggle_star(window, cx)));
        }
        star
    }

    /// The popover that opens when a page is starred.
    pub(super) fn star_popover(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let star = self.org.star.as_ref()?;
        let panel = menu_panel("star-popover", colors)
            .right(px(64.))
            .top(px(STRIP_HEIGHT + TOOLBAR_HEIGHT - 4.))
            .w(px(300.))
            .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                let name = view.org.star.as_ref().map(|s| s.input.read(cx).value().to_owned());
                view.finish_star(name, cx);
            }))
            .child(crate::ui::heading("Bookmark saved", colors))
            .child(
                div()
                    .h(px(36.))
                    .mx(px(2.))
                    .mb(px(6.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(radius::CONTROL))
                    .bg(colors.field)
                    .child(star.input.clone()),
            )
            .child(separator(colors))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .pt(px(4.))
                    .child(
                        chip("star-remove", "Remove", false, colors)
                            .on_click(cx.listener(|view, _, _, cx| view.remove_star(cx))),
                    )
                    .child(chip("star-done", "Done", true, colors).on_click(cx.listener(
                        |view, _, _, cx| {
                            let name = view.org.star.as_ref().map(|s| s.input.read(cx).value().to_owned());
                            view.finish_star(name, cx);
                        },
                    ))),
            );
        Some(pop_in(panel, "star-in").into_any_element())
    }
}
