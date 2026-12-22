//! The toolbar under the tab strip: navigation, the address field, and the
//! tool buttons. Look and spacing follow the upstream UI's chrome (28 px flat buttons,
//! a 14 px address plate on the toolbar tone, a hairline under the bar).

use gpui::{Context, Window, div, prelude::*, px};

use super::{BrowserWindow, Popup, Tab};
use crate::{
    host::TabCommand,
    icons::{Icon, glyph},
    palette::{Palette, radius, text},
    ui::{icon_button, menu_panel, toggle_button},
};

/// Height of the toolbar.
pub(super) const TOOLBAR_HEIGHT: f32 = 44.;

impl BrowserWindow {
    pub(super) fn toolbar(
        &self,
        colors: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let nav = self.current().and_then(|tab| tab.state.navigation.as_ref());
        let back = nav.is_some_and(|nav| nav.can_go_back);
        let forward = nav.is_some_and(|nav| nav.can_go_forward);
        let loading = self.current().is_some_and(|tab| tab.state.loading);
        let focused = self.address.read(cx).focus.is_focused(window);
        let url = self.current().map_or("about:blank", Tab::url);
        let site_icon = if url.starts_with("https:") {
            Icon::Lock
        } else if url.starts_with("http:") {
            Icon::LockOpen
        } else if crate::start_page::is_start_page(url) || url == "about:blank" {
            Icon::Search
        } else {
            Icon::Globe
        };
        div()
            .h(px(TOOLBAR_HEIGHT))
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(8.))
            .bg(colors.toolbar)
            .border_b_1()
            .border_color(colors.border)
            .flex_shrink_0()
            .child(
                icon_button("back", Icon::Back, "Go back", back, colors).on_click(cx.listener(
                    move |view, _, _, _| {
                        if back {
                            view.send(TabCommand::History(-1));
                        }
                    },
                )),
            )
            .child(
                icon_button("forward", Icon::Forward, "Go forward", forward, colors).on_click(
                    cx.listener(move |view, _, _, _| {
                        if forward {
                            view.send(TabCommand::History(1));
                        }
                    }),
                ),
            )
            .child(
                icon_button(
                    "reload",
                    if loading { Icon::Stop } else { Icon::Reload },
                    if loading { "Stop loading" } else { "Reload" },
                    true,
                    colors,
                )
                .on_click(cx.listener(|view, _, _, _| view.reload_or_stop())),
            )
            .child(
                div()
                    .id("address-field")
                    .ml(px(6.))
                    .mr(px(6.))
                    .flex_1()
                    .flex()
                    .gap(px(2.))
                    .items_center()
                    .h(px(32.))
                    .min_w_0()
                    .rounded(px(radius::CONTROL))
                    .border_1()
                    .border_color(if focused {
                        colors.border_strong
                    } else {
                        colors.off
                    })
                    .bg(colors.field)
                    .pl(px(3.))
                    .pr(px(10.))
                    .child(
                        icon_button("site-info", site_icon, "Site information", true, colors)
                            .size(px(26.))
                            .on_click(
                                cx.listener(|view, _, _, cx| view.toggle_popup(Popup::Site, cx)),
                            ),
                    )
                    .child(self.address.clone())
                    .child(self.star_button(colors, cx)),
            )
            .when(self.private, |bar| {
                // A private window: its profile is deleted when it closes.
                bar.child(
                    div()
                        .h(px(26.))
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .rounded(px(radius::CONTROL_COMPACT))
                        .bg(colors.fill)
                        .text_size(px(text::LABEL))
                        .text_color(colors.muted)
                        .child(glyph(Icon::Incognito, colors.muted))
                        .child("Private"),
                )
            })
            .child(
                icon_button("search-tabs", Icon::Search, "Search tabs", true, colors)
                    .on_click(cx.listener(|view, _, window, cx| view.open_search(window, cx))),
            )
            .child(
                icon_button("downloads", Icon::Download, "Downloads", true, colors)
                    .on_click(cx.listener(|view, _, window, cx| view.show_downloads(window, cx))),
            )
            .child(
                icon_button("extensions", Icon::Puzzle, "Extensions", true, colors).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.run_command("browser.extensions", window, cx);
                    }),
                ),
            )
            .child(
                icon_button("profile-sync", Icon::Globe, "Profile and sync", true, colors).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.open_internal("aries://settings/#account", window, cx);
                    }),
                ),
            )
            .child(
                toggle_button("ai-toggle", Icon::Sparkles, "Aries AI", self.ai_open, colors)
                    .on_click(cx.listener(|view, _, window, cx| view.toggle_ai(window, cx))),
            )
            .child(
                toggle_button(
                    "menu",
                    Icon::Menu,
                    "Aries menu",
                    self.popup == Some(Popup::Menu),
                    colors,
                )
                .on_click(cx.listener(|view, _, _, cx| view.toggle_popup(Popup::Menu, cx))),
            )
    }

    /// The site information sheet under the lock button: permissions, ad
    /// blocking for the site, zoom and stored site data (`site_panel.rs`).
    pub(super) fn site_panel(&self, colors: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let url = self.current().map_or("about:blank", Tab::url).to_owned();
        let zoom = self.current().map_or(1., |tab| tab.zoom);
        let info = super::site_panel::SiteInfo::for_url(&url, zoom);
        let applied = info.clone();
        super::site_panel::panel(
            &info,
            colors,
            cx,
            |view, _, cx| {
                view.popup = None;
                cx.notify();
            },
            move |view, action, _, cx| {
                let reload = super::site_panel::apply(&applied, &action);
                if matches!(action, super::site_panel::SiteAction::ResetZoom) {
                    view.change_zoom(0, cx);
                }
                if reload && let Some(tab) = view.current() {
                    let target = tab.state.pending_url.clone();
                    view.send(TabCommand::Navigate(target));
                }
                cx.notify();
            },
        )
    }

    /// Address suggestions under the field.
    pub(super) fn address_suggestions(
        &self,
        colors: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let address = self.address.read(cx);
        if !address.focus.is_focused(window) || self.popup.is_some() {
            return None;
        }
        let suggestions = address.suggestions();
        if suggestions.is_empty() {
            return None;
        }
        let highlighted = address.selected_suggestion;
        let rows = suggestions
            .into_iter()
            .enumerate()
            .map(|(index, entry)| (index, entry.url.clone(), entry.title.clone()))
            .collect::<Vec<_>>();
        let panel = menu_panel("address-suggestions", colors)
            .top(px(82.))
            .left(px(96.))
            .right(px(150.))
            .children(rows.into_iter().map(|(index, url, title)| {
                let destination = url.clone();
                // Answers, @scope hints, tabs and commands show only their title.
                let special = crate::address::is_special(&url);
                let icon = if url.starts_with(crate::address::ANSWER_PREFIX) {
                    Icon::Search
                } else if special {
                    Icon::Sparkles
                } else {
                    Icon::Globe
                };
                let label = if title.is_empty() { url.clone() } else { title };
                div()
                    .id(("address-suggestion", index))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(radius::CONTROL_COMPACT))
                    .bg(if highlighted == Some(index) {
                        colors.row_active
                    } else {
                        colors.off
                    })
                    .hover_style(move |style| style.bg(colors.hover))
                    .cursor_pointer()
                    .child(glyph(icon, colors.muted))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(text::BODY))
                                    .truncate()
                                    .child(label),
                            )
                            .when(!special, |column| {
                                column.child(
                                    div()
                                        .text_size(px(text::LABEL))
                                        .text_color(colors.faint)
                                        .truncate()
                                        .child(url),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_address(&destination, window, cx);
                    }))
            }));
        Some(panel)
    }
}
