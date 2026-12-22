//! The horizontal tab strip across the top of the window.
//!
//! Tabs run left to right like Chrome and Edge. Their look follows the upstream UI's
//! tab row (features/tabs/components/TabRow.svelte): the current tab is a lit
//! plate, hover is a whisper, the close control appears on hover, and a
//! favicon or the upstream UI-style fallback glyph leads the title.

use gpui::{
    AnyElement, Context, FontWeight, MouseButton, MouseDownEvent, SharedString, Window, div,
    prelude::*, px, rgb,
};

use super::{
    BrowserWindow, DraggedTab, Tab, TabId,
    library::{ForeignDrag, current_drag, set_drag, shareable_url},
    tab_groups::{DEFAULT_SPACE, EditTarget, GROUP_COLORS, GROUP_COLOR_NAMES, Sheet, read_profile, site_of},
};
use crate::{
    icons::{Icon, glyph},
    page_commands::library::store,
    palette::{Palette, radius, text},
    ui::{heading, icon_button, menu_item, menu_panel, pop_in, separator},
};

/// Height of the strip.
pub(super) const STRIP_HEIGHT: f32 = 40.;

impl BrowserWindow {
    pub(super) fn tab_strip(&self, colors: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        // Saves the session and publishes the closed tabs; see library.rs.
        self.library_tick();
        let left_inset = if cfg!(target_os = "macos") { 80. } else { 8. };
        let space = self.org.space;
        let spaces = read_profile(|p| p.spaces.clone());
        let essentials = read_profile(|p| p.essentials.clone());
        let space_name = if space == DEFAULT_SPACE {
            None
        } else {
            spaces.iter().find(|s| s.id == space).map(|s| s.name.clone())
        };

        // Tabs of the active space; pinned ones first (normalize_order keeps it so).
        let in_space: Vec<&Tab> = self
            .tabs
            .iter()
            .filter(|tab| !tab.hidden && self.org.space_of(tab.id) == space)
            .collect();
        let pinned: Vec<AnyElement> = in_space
            .iter()
            .filter(|tab| self.org.is_pinned(tab.id))
            .map(|tab| self.tab_view(tab, colors, true, cx).into_any_element())
            .collect();
        let mut normal: Vec<AnyElement> = Vec::new();
        let mut chip_done: Vec<u32> = Vec::new();
        for tab in in_space.iter().filter(|tab| !self.org.is_pinned(tab.id)) {
            if let Some(group) = self.org.group_of(tab.id) {
                if !chip_done.contains(&group.id) {
                    chip_done.push(group.id);
                    normal.push(self.group_chip(group.id, colors, cx).into_any_element());
                }
                if group.collapsed && tab.id != self.active {
                    continue;
                }
            }
            normal.push(self.tab_view(tab, colors, false, cx).into_any_element());
        }

        let essential_tiles: Vec<AnyElement> = essentials
            .iter()
            .enumerate()
            .map(|(index, essential)| {
                let site = essential.site.clone();
                let url = essential.url.clone();
                let open = self.tabs.iter().find(|tab| {
                    shareable_url(tab)
                        .and_then(|u| site_of(&u))
                        .is_some_and(|s| s == essential.site)
                });
                let active = open.is_some_and(|tab| tab.id == self.active);
                let icon = match open.and_then(|tab| tab.state.favicon.clone()) {
                    Some(icon) => gpui::img(icon).size(px(16.)).rounded(px(4.)).into_any_element(),
                    None => glyph(Icon::Globe, colors.muted).into_any_element(),
                };
                div()
                    .id(("essential", index))
                    .size(px(32.))
                    .mb(px(3.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(radius::ROW))
                    .cursor_pointer()
                    .bg(if active { colors.toolbar } else { colors.off })
                    .hover_style(move |style| style.bg(colors.row_active))
                    .opacity(if open.is_some() { 1. } else { 0.75 })
                    .tooltip(move |_, cx| {
                        cx.new(|_| crate::ui::Tooltip("Essential")).into()
                    })
                    .child(icon)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_essential(&site, &url, window, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                            view.popup = None;
                            view.tab_menu = None;
                            view.org.sheet = Sheet::Essential(index, event.position);
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        let spaces_button = div()
            .id("spaces-button")
            .h(px(30.))
            .mb(px(3.))
            .mr(px(4.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(4.))
            .flex_shrink_0()
            .rounded(px(radius::ROW))
            .cursor_pointer()
            .bg(colors.off)
            .text_color(colors.label)
            .hover_style(move |style| style.bg(colors.row_active))
            .child(glyph(Icon::Layers, colors.label))
            .when_some(space_name, |button, name| {
                button.child(div().max_w(px(90.)).truncate().child(name))
            })
            .on_click(cx.listener(|view, _, _, cx| {
                view.popup = None;
                view.tab_menu = None;
                view.org.sheet = if view.org.sheet == Sheet::Spaces { Sheet::None } else { Sheet::Spaces };
                cx.notify();
            }));

        div()
            .flex()
            .items_end()
            .h(px(STRIP_HEIGHT))
            .pl(px(left_inset))
            .pr(px(8.))
            .bg(colors.frame)
            .flex_shrink_0()
            .child(spaces_button)
            .children(essential_tiles)
            .children(pinned)
            .child(
                div()
                    .id("tabs")
                    .flex()
                    .items_end()
                    .min_w_0()
                    .gap(px(2.))
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .children(normal),
            )
            .child(
                icon_button("new-tab", Icon::Add, "New tab", true, colors)
                    .mb(px(5.))
                    .ml(px(4.))
                    .on_click(cx.listener(|view, _, window, cx| view.add_tab(None, window, cx))),
            )
            .child(
                icon_button("recently-closed", Icon::History, "Recently closed and session", true, colors)
                    .mb(px(5.))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.popup = None;
                        view.tab_menu = None;
                        view.org.sheet = if view.org.sheet == Sheet::Closed { Sheet::None } else { Sheet::Closed };
                        cx.notify();
                    })),
            )
            .child(
                icon_button("search-tabs", Icon::Search, "Search tabs", true, colors)
                    .mb(px(5.))
                    .on_click(cx.listener(|view, _, window, cx| view.open_search(window, cx))),
            )
            .child(
                // Empty strip space drags the window; double click maximizes.
                // A tab dropped here from another window joins this one.
                div()
                    .id("strip-empty")
                    .flex_1()
                    .when(cfg!(target_os = "macos"), |region| {
                        region.min_w(px(40.)).flex_shrink_0()
                    })
                    .h_full()
                    .on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 {
                            window.zoom_window();
                        } else {
                            window.start_window_move();
                        }
                    })
                    .on_drop(cx.listener(|view, tab: &DraggedTab, window, cx| {
                        match current_drag() {
                            Some(drag) if drag.serial != view.org.serial => {
                                view.adopt_foreign(drag, None, window, cx)
                            }
                            _ => {
                                if let Some(last) = view.tabs.last().map(|t| t.id) {
                                    view.drop_on_tab(tab.id, last, cx);
                                }
                            }
                        }
                    })),
            )
    }

    /// The colored chip that heads a tab group: dot, name, count when collapsed.
    fn group_chip(&self, group: u32, colors: Palette, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let (name, color, collapsed) = self
            .org
            .groups
            .iter()
            .find(|g| g.id == group)
            .map(|g| (g.name.clone(), g.color, g.collapsed))
            .unwrap_or_default();
        let hue = rgb(GROUP_COLORS[color as usize % GROUP_COLORS.len()]);
        let count = self.org.tab_group.values().filter(|g| **g == group).count();
        let label = match (name.is_empty(), collapsed) {
            (true, true) => format!("{count}"),
            (false, true) => format!("{name} ({count})"),
            (false, false) => name,
            (true, false) => String::new(),
        };
        div()
            .id(("group", group as usize))
            .h(px(22.))
            .mb(px(7.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(5.))
            .flex_shrink_0()
            .rounded(px(radius::CONTROL_COMPACT))
            .cursor_pointer()
            .bg(hue)
            .text_size(px(text::LABEL))
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors.on_accent)
            .child(div().size(px(6.)).rounded_full().bg(colors.on_accent).opacity(0.7))
            .when(!label.is_empty(), |chip| chip.child(div().max_w(px(120.)).truncate().child(label)))
            .on_click(cx.listener(move |view, _, _, cx| view.group_toggle(group, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    view.popup = None;
                    view.tab_menu = None;
                    view.org.sheet = Sheet::Group(group, event.position);
                    cx.notify();
                }),
            )
            .on_drop(cx.listener(move |view, tab: &DraggedTab, window, cx| {
                match current_drag() {
                    Some(drag) if drag.serial != view.org.serial => {
                        view.adopt_foreign(drag, None, window, cx);
                        let id = view.active;
                        view.group_add(id, group, cx);
                    }
                    _ => view.group_add(tab.id, group, cx),
                }
            }))
    }

    fn tab_view(&self, tab: &Tab, colors: Palette, pinned: bool, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let id = tab.id;
        let active = id == self.active;
        let title = SharedString::from(tab.title());
        let busy = tab.state.loading;
        let muted = self.org.muted.contains(&id);
        let group_color = self
            .org
            .group_of(id)
            .map(|g| rgb(GROUP_COLORS[g.color as usize % GROUP_COLORS.len()]));
        let group = SharedString::from(format!("tab-{id}"));
        let marker = match (busy, tab.connection.is_none(), tab.state.favicon.as_ref()) {
            (true, _, _) => glyph(Icon::Loading, colors.accent).into_any_element(),
            (false, true, _) => glyph(Icon::Download, colors.muted).into_any_element(),
            (false, false, Some(icon)) => gpui::img(icon.clone())
                .size(px(16.))
                .rounded(px(4.))
                .flex_shrink_0()
                .into_any_element(),
            (false, false, None) => glyph(Icon::Globe, colors.muted).into_any_element(),
        };
        let close = icon_button(("close", id as usize), Icon::Close, "Close tab", true, colors)
            .size(px(22.))
            .rounded(px(radius::INSET))
            .when(!active, |close| {
                close
                    .opacity(0.)
                    .group_hover_style(group.clone(), |style| style.opacity(1.))
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.close_tab(id, window, cx);
            }));
        // Dragging records what another window needs to take the tab over.
        let info = ForeignDrag {
            serial: self.org.serial,
            id,
            url: shareable_url(tab),
            pinned,
        };
        div()
            .id(("tab", id as usize))
            .group(group)
            // The current tab is a plate that joins the toolbar below; the
            // others are 4 px shorter and only wash on hover.
            .h(px(if active { 36. } else { 30. }))
            .when(!active, |tab| tab.mb(px(3.)))
            .when(!pinned, |tab| tab.max_w(px(220.)).min_w(px(96.)).w(px(180.)).flex_shrink_1())
            .when(pinned, |tab| tab.w(px(40.)).flex_shrink_0().justify_center())
            .flex()
            .gap(px(8.))
            .items_center()
            .when(!pinned, |tab| tab.pl(px(10.)).pr(px(4.)))
            .text_size(px(text::BODY))
            .rounded_t(px(radius::ROW))
            .when(!active, |tab| tab.rounded_b(px(radius::ROW)))
            .bg(if active { colors.toolbar } else { colors.off })
            .text_color(if active { colors.text } else { colors.label })
            .when(active, |tab| tab.font_weight(FontWeight::MEDIUM))
            .when(!active, |tab| {
                tab.hover_style(move |style| style.bg(colors.row_active))
            })
            // A grouped tab carries its group's color along its foot.
            .when_some(group_color, |tab, color| tab.border_b_2().border_color(color))
            .on_click(cx.listener(move |view, _, window, cx| view.select_tab(id, window, cx)))
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |view, _, window, cx| view.close_tab(id, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    view.popup = None;
                    view.context_menu = None;
                    view.org.sheet = Sheet::None;
                    view.tab_menu = Some((event.position, id));
                    cx.notify();
                }),
            )
            .on_drag(
                DraggedTab {
                    id,
                    title: title.clone(),
                },
                move |dragged, _, _, cx| {
                    set_drag(Some(info.clone()));
                    cx.new(|_| DraggedTab {
                        id: dragged.id,
                        title: dragged.title.clone(),
                    })
                },
            )
            .on_drop(cx.listener(move |view, tab: &DraggedTab, window, cx| {
                match current_drag() {
                    Some(drag) if drag.serial != view.org.serial => {
                        view.adopt_foreign(drag, Some(id), window, cx)
                    }
                    _ => view.drop_on_tab(tab.id, id, cx),
                }
            }))
            .child(marker)
            .when(!pinned, |row| row.child(div().flex_1().min_w_0().truncate().child(title)))
            .when(muted && !pinned, |row| {
                row.child(
                    div()
                        .px(px(5.))
                        .rounded(px(radius::INSET))
                        .bg(colors.fill)
                        .text_size(px(10.))
                        .text_color(colors.muted)
                        .child("Muted"),
                )
            })
            .when(!pinned, |row| row.child(close))
            .when(pinned && muted, |row| row.opacity(0.6))
    }

    /// Everything the library draws above the page: the tab menu, the
    /// strip's sheets, the naming field and the star popover. One zero-cost
    /// layer (no hitbox of its own) holds them all, so `browser.rs` needs
    /// only this one call in its render.
    pub(super) fn tab_menu_view(
        &self,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut layer = div().absolute().top_0().left_0().size_full();
        let mut any = false;
        let parts = [
            self.tab_menu_panel(colors, cx),
            self.strip_sheet(colors, cx),
            self.edit_field(colors, cx),
            self.bar_folder_sheet(colors, cx),
            self.star_popover(colors, cx),
        ];
        for part in parts.into_iter().flatten() {
            any = true;
            layer = layer.child(part);
        }
        any.then(|| layer.into_any_element())
    }

    /// Floating field to name a group or a new space.
    fn edit_field(&self, colors: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let edit = self.org.edit.as_ref()?;
        let title = match edit.target {
            EditTarget::Group(_) => "Group name",
            EditTarget::Space(_) => "Space name",
            EditTarget::NewSpace => "New space",
        };
        let panel = menu_panel("edit-field", colors)
            .left(px(12.))
            .top(px(STRIP_HEIGHT))
            .w(px(260.))
            .on_mouse_down_out(cx.listener(|view, _, window, cx| view.finish_edit(None, window, cx)))
            .child(heading(title, colors))
            .child(
                div()
                    .h(px(36.))
                    .mx(px(2.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(radius::CONTROL))
                    .bg(colors.field)
                    .child(edit.input.clone()),
            )
            .child(
                div()
                    .px(px(8.))
                    .pt(px(6.))
                    .text_size(px(text::CAPTION))
                    .text_color(colors.faint)
                    .child("Press Enter to save, Esc to cancel"),
            );
        Some(pop_in(panel, "edit-in").into_any_element())
    }

    /// Spaces, recently closed, group and essential menus.
    fn strip_sheet(&self, colors: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.org.sheet {
            Sheet::None | Sheet::BarFolder(..) => None,
            Sheet::Spaces => {
                let spaces = read_profile(|p| p.spaces.clone());
                let mut panel = menu_panel("spaces-sheet", colors)
                    .left(px(8.))
                    .top(px(STRIP_HEIGHT))
                    .w(px(240.))
                    .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                        view.org.sheet = Sheet::None;
                        cx.notify();
                    }))
                    .child(heading("Spaces", colors))
                    .child(
                        menu_item(
                            "space-main",
                            (self.org.space == DEFAULT_SPACE).then_some(Icon::Tick),
                            "Main",
                            None,
                            colors,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.switch_space(DEFAULT_SPACE, window, cx)
                        })),
                    );
                for space in spaces {
                    let id = space.id;
                    let label = match &space.icon {
                        Some(icon) => format!("{icon} {}", space.name),
                        None => space.name.clone(),
                    };
                    panel = panel.child(
                        menu_item(
                            ("space", id as usize),
                            (self.org.space == id).then_some(Icon::Tick),
                            label,
                            None,
                            colors,
                        )
                        .on_click(cx.listener(move |view, _, window, cx| view.switch_space(id, window, cx))),
                    );
                }
                panel = panel.child(separator(colors)).child(
                    menu_item("space-new", Some(Icon::Add), "New space…", None, colors).on_click(
                        cx.listener(|view, _, window, cx| {
                            view.start_edit(EditTarget::NewSpace, String::new(), window, cx)
                        }),
                    ),
                );
                if self.org.space != DEFAULT_SPACE {
                    let id = self.org.space;
                    let current = read_profile(|p| {
                        p.spaces.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_default()
                    });
                    panel = panel
                        .child(
                            menu_item("space-rename", Some(Icon::Edit), "Rename this space…", None, colors)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.start_edit(EditTarget::Space(id), current.clone(), window, cx)
                                })),
                        )
                        .child(
                            menu_item("space-delete", Some(Icon::Delete), "Delete space (tabs move to Main)", None, colors)
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.org.sheet = Sheet::None;
                                    view.handle_library_request(
                                        crate::page_commands::library::WindowRequest::SpaceDelete(id),
                                        window,
                                        cx,
                                    );
                                })),
                        );
                }
                Some(pop_in(panel, "spaces-in").into_any_element())
            }
            Sheet::Closed => {
                let closed = self.closed_entries();
                let restore_on = read_profile(|p| p.restore);
                let mut panel = menu_panel("closed-sheet", colors)
                    .right(px(8.))
                    .top(px(STRIP_HEIGHT))
                    .w(px(300.))
                    .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                        view.org.sheet = Sheet::None;
                        cx.notify();
                    }))
                    .child(heading("Recently closed", colors));
                if closed.is_empty() {
                    panel = panel.child(
                        div().px(px(8.)).py(px(6.)).text_color(colors.faint).child("No closed tabs"),
                    );
                }
                for entry in closed.into_iter().take(10) {
                    let index = entry.index;
                    panel = panel.child(
                        menu_item(("closed", index), Some(Icon::History), entry.title, None, colors)
                            .on_click(cx.listener(move |view, _, window, cx| view.reopen_nth(index, window, cx))),
                    );
                }
                panel = panel.child(separator(colors)).child(heading("Session", colors));
                if !self.org.previous.is_empty() {
                    let count = self.org.previous.len();
                    panel = panel.child(
                        menu_item(
                            "session-restore",
                            Some(Icon::Reload),
                            format!("Restore previous session ({count} tabs)"),
                            None,
                            colors,
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.org.sheet = Sheet::None;
                            view.restore_previous(window, cx);
                        })),
                    );
                }
                panel = panel.child(
                    menu_item(
                        "session-startup",
                        restore_on.then_some(Icon::Tick),
                        "Restore tabs when Aries starts",
                        None,
                        colors,
                    )
                    .on_click(cx.listener(move |view, _, _, cx| view.set_restore_on_start(!restore_on, cx))),
                );
                Some(pop_in(panel, "closed-in").into_any_element())
            }
            Sheet::Group(group, at) => {
                let mut swatches = div().flex().gap(px(6.)).px(px(8.)).py(px(6.));
                for (index, hue) in GROUP_COLORS.iter().enumerate() {
                    swatches = swatches.child(
                        div()
                            .id(("group-color", index))
                            .size(px(18.))
                            .rounded_full()
                            .cursor_pointer()
                            .bg(rgb(*hue))
                            .tooltip(move |_, cx| {
                                cx.new(|_| crate::ui::Tooltip(GROUP_COLOR_NAMES[index])).into()
                            })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.group_set_color(group, index as u8, cx);
                            })),
                    );
                }
                let name = self
                    .org
                    .groups
                    .iter()
                    .find(|g| g.id == group)
                    .map(|g| g.name.clone())
                    .unwrap_or_default();
                let panel = menu_panel("group-sheet", colors)
                    .left(at.x)
                    .top(at.y)
                    .w(px(240.))
                    .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                        view.org.sheet = Sheet::None;
                        cx.notify();
                    }))
                    .child(
                        menu_item("group-rename", Some(Icon::Edit), "Name group…", None, colors).on_click(
                            cx.listener(move |view, _, window, cx| {
                                view.start_edit(EditTarget::Group(group), name.clone(), window, cx)
                            }),
                        ),
                    )
                    .child(swatches)
                    .child(separator(colors))
                    .child(
                        menu_item("group-ungroup", None, "Ungroup", None, colors).on_click(cx.listener(
                            move |view, _, _, cx| {
                                view.org.sheet = Sheet::None;
                                view.group_ungroup(group, cx);
                            },
                        )),
                    )
                    .child(
                        menu_item("group-close", Some(Icon::Close), "Close group", None, colors).on_click(
                            cx.listener(move |view, _, window, cx| {
                                view.org.sheet = Sheet::None;
                                view.group_close(group, window, cx);
                            }),
                        ),
                    );
                Some(pop_in(panel, "group-in").into_any_element())
            }
            Sheet::Essential(index, at) => {
                let entry = read_profile(|p| p.essentials.get(index).cloned())?;
                let site = entry.site.clone();
                let url = entry.url.clone();
                let release = entry.site.clone();
                let panel = menu_panel("essential-sheet", colors)
                    .left(at.x)
                    .top(at.y)
                    .w(px(220.))
                    .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                        view.org.sheet = Sheet::None;
                        cx.notify();
                    }))
                    .child(
                        menu_item("essential-open", Some(Icon::NewWindow), "Open", None, colors).on_click(
                            cx.listener(move |view, _, window, cx| {
                                view.org.sheet = Sheet::None;
                                view.open_essential(&site, &url, window, cx);
                            }),
                        ),
                    )
                    .child(
                        menu_item("essential-remove", Some(Icon::Remove), "Remove from essentials", None, colors)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.org.sheet = Sheet::None;
                                view.release_essential(&release);
                                cx.notify();
                            })),
                    );
                Some(pop_in(panel, "essential-in").into_any_element())
            }
        }
    }

    /// Right-click menu of a tab (the upstream UI tab context menu, plus pin, mute,
    /// essentials, groups, spaces and moving to a new window).
    fn tab_menu_panel(&self, colors: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (position, id) = self.tab_menu?;
        let url = self
            .tabs
            .iter()
            .find(|tab| tab.id == id)
            .map(|tab| tab.url().to_owned())
            .unwrap_or_default();
        let shareable = self.tabs.iter().find(|tab| tab.id == id).and_then(shareable_url);
        let has_page = !url.is_empty() && url != "about:blank";
        let last = self.tabs.last().is_some_and(|tab| tab.id == id);
        let only = self.tabs.len() == 1;
        let pinned = self.org.is_pinned(id);
        let in_split = self.split.as_ref().is_some_and(|split| split.contains(id));
        let muted = self.org.muted.contains(&id);
        let site = shareable.as_deref().and_then(site_of);
        let is_essential = site
            .as_ref()
            .is_some_and(|s| read_profile(|p| p.essentials.iter().any(|e| &e.site == s)));
        let in_group = self.org.tab_group.get(&id).copied();
        let groups: Vec<(u32, String, u8)> = self
            .org
            .groups
            .iter()
            .filter(|g| self.tabs.iter().any(|t| self.org.tab_group.get(&t.id) == Some(&g.id) && self.org.space_of(t.id) == self.org.space))
            .map(|g| (g.id, g.name.clone(), g.color))
            .collect();
        let spaces = read_profile(|p| p.spaces.clone());
        let current_space = self.org.space_of(id);
        let mut panel = menu_panel("tab-menu", colors)
            .left(position.x)
            .top(position.y)
            .w(px(240.))
            .max_h(px(560.))
            .overflow_y_scroll()
            .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                view.tab_menu = None;
                cx.notify();
            }))
            .child(
                menu_item("tab-new", Some(Icon::Add), "New tab", Some("Ctrl+T"), colors)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.tab_menu = None;
                        view.add_tab(None, window, cx);
                    })),
            )
            .child(
                menu_item("tab-reload", Some(Icon::Reload), "Reload", Some("Ctrl+R"), colors)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.tab_menu = None;
                        view.select_tab(id, window, cx);
                        view.send(crate::host::TabCommand::Navigate(None));
                        cx.notify();
                    })),
            )
            .child(
                menu_item("tab-duplicate", Some(Icon::Copy), "Duplicate", None, colors)
                    .on_click(cx.listener({
                        let url = url.clone();
                        move |view, _, window, cx| {
                            view.tab_menu = None;
                            if has_page {
                                view.add_tab(Some(url.clone()), window, cx);
                            }
                            cx.notify();
                        }
                    })),
            )
            .child(separator(colors))
            .child(
                menu_item(
                    "tab-split",
                    Some(Icon::SidebarRight),
                    if in_split {
                        "Close split view"
                    } else if id == self.active {
                        "Split with a new tab"
                    } else {
                        "Open in split view"
                    },
                    None,
                    colors,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.tab_menu = None;
                    if in_split {
                        view.split_close(window, cx);
                    } else if id == view.active {
                        view.split_toggle(window, cx);
                    } else {
                        view.split_open(id, true, window, cx);
                    }
                })),
            )
            .when(in_split, |panel| {
                panel.child(
                    menu_item("tab-split-swap", Some(Icon::Layers), "Swap split sides", None, colors).on_click(
                        cx.listener(|view, _, _, cx| {
                            view.tab_menu = None;
                            view.split_swap(cx);
                        }),
                    ),
                )
            })
            .child(separator(colors))
            .child(
                menu_item(
                    "tab-pin",
                    Some(Icon::Pin),
                    if pinned { "Unpin tab" } else { "Pin tab" },
                    None,
                    colors,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.tab_menu = None;
                    view.set_pinned(id, !pinned, cx);
                })),
            )
            .child(
                menu_item(
                    "tab-mute",
                    None,
                    if muted { "Unmute site" } else { "Mute site" },
                    None,
                    colors,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.tab_menu = None;
                    view.set_muted(id, !muted, window, cx);
                })),
            );
        if let Some(site) = site.clone() {
            let address = shareable.clone().unwrap_or_default();
            let title = self.tabs.iter().find(|t| t.id == id).map(Tab::title).unwrap_or_default();
            panel = panel.child(
                menu_item(
                    "tab-essential",
                    Some(Icon::Star),
                    if is_essential { "Remove from essentials" } else { "Add to essentials" },
                    None,
                    colors,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.tab_menu = None;
                    if is_essential {
                        view.release_essential(&site);
                    } else {
                        view.keep_essential(site.clone(), address.clone(), title.clone());
                    }
                    cx.notify();
                })),
            );
        }
        if let Some(address) = shareable.clone()
            && (address.starts_with("http://") || address.starts_with("https://"))
        {
            let title = self.tabs.iter().find(|t| t.id == id).map(Tab::title).unwrap_or_default();
            panel = panel.child(
                menu_item("tab-bookmark", Some(Icon::Bookmark), "Bookmark tab", None, colors).on_click(
                    cx.listener(move |view, _, _, cx| {
                        view.tab_menu = None;
                        if store::find_url(&address).is_none() {
                            let _ = store::add_link(None, &title, &address);
                        }
                        crate::page_commands::library::send_all(
                            &crate::page_commands::library::WindowRequest::BookmarksChanged,
                        );
                        cx.notify();
                    }),
                ),
            );
        }
        panel = panel.child(separator(colors)).child(heading("Group", colors));
        panel = panel.child(
            menu_item("tab-group-new", Some(Icon::Layers), "Add to new group", None, colors).on_click(
                cx.listener(move |view, _, window, cx| {
                    view.tab_menu = None;
                    view.group_new_for(id, window, cx);
                }),
            ),
        );
        for (group, name, color) in groups {
            if in_group == Some(group) {
                continue;
            }
            let label = if name.is_empty() {
                format!("Add to {} group", GROUP_COLOR_NAMES[color as usize % GROUP_COLOR_NAMES.len()])
            } else {
                format!("Add to {name}")
            };
            panel = panel.child(
                menu_item(("tab-group", group as usize), None, label, None, colors).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.tab_menu = None;
                        view.group_add(id, group, cx);
                    },
                )),
            );
        }
        if in_group.is_some() {
            panel = panel.child(
                menu_item("tab-group-remove", None, "Remove from group", None, colors).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.tab_menu = None;
                        view.group_remove(id, cx);
                    },
                )),
            );
        }
        if !spaces.is_empty() {
            panel = panel.child(separator(colors)).child(heading("Move to space", colors));
            if current_space != DEFAULT_SPACE {
                panel = panel.child(menu_item("tab-space-main", None, "Main", None, colors).on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.tab_menu = None;
                        view.handle_library_request(
                            crate::page_commands::library::WindowRequest::SpaceMoveTab { tab: id, space: DEFAULT_SPACE },
                            window,
                            cx,
                        );
                    }),
                ));
            }
            for space in spaces.into_iter().filter(|s| s.id != current_space) {
                let target = space.id;
                panel = panel.child(
                    menu_item(("tab-space", target as usize), None, space.name, None, colors).on_click(
                        cx.listener(move |view, _, window, cx| {
                            view.tab_menu = None;
                            view.handle_library_request(
                                crate::page_commands::library::WindowRequest::SpaceMoveTab { tab: id, space: target },
                                window,
                                cx,
                            );
                        }),
                    ),
                );
            }
        }
        panel = panel
            .child(separator(colors))
            .child(
                menu_item("tab-detach", Some(Icon::NewWindow), "Move to new window", None, colors)
                    .opacity(if only { 0.45 } else { 1. })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.tab_menu = None;
                        view.detach_tab(id, window, cx);
                    })),
            )
            .child(separator(colors))
            .child(
                menu_item("tab-close", Some(Icon::Close), "Close tab", Some("Ctrl+W"), colors)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.tab_menu = None;
                        view.close_tab(id, window, cx);
                    })),
            )
            .child(
                menu_item("tab-close-others", None, "Close other tabs", None, colors)
                    .opacity(if only { 0.45 } else { 1. })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.tab_menu = None;
                        view.close_other_tabs(id, window, cx);
                    })),
            )
            .child(
                menu_item("tab-close-right", None, "Close tabs to the right", None, colors)
                    .opacity(if last { 0.45 } else { 1. })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.tab_menu = None;
                        view.close_tabs_after(id, window, cx);
                    })),
            )
            .child(separator(colors))
            .child(
                menu_item(
                    "tab-reopen",
                    Some(Icon::History),
                    "Reopen closed tab",
                    Some("Ctrl+Shift+T"),
                    colors,
                )
                .opacity(if self.closed.is_empty() { 0.45 } else { 1. })
                .on_click(cx.listener(|view, _, window, cx| {
                    view.tab_menu = None;
                    view.reopen(window, cx);
                })),
            );
        Some(pop_in(panel, "tab-menu-in").into_any_element())
    }

    pub(super) fn close_other_tabs(&mut self, keep: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let others: Vec<TabId> = self
            .tabs
            .iter()
            .filter(|tab| !tab.hidden)
            .map(|tab| tab.id)
            .filter(|id| *id != keep)
            .collect();
        self.select_tab(keep, window, cx);
        for id in others {
            self.close_tab(id, window, cx);
        }
    }

    pub(super) fn close_tabs_after(&mut self, from: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == from) else {
            return;
        };
        let later: Vec<TabId> = self.tabs[index + 1..].iter().map(|tab| tab.id).collect();
        for id in later {
            self.close_tab(id, window, cx);
        }
    }
}

/// The drag preview of a tab, in the upstream UI's float-sheet look.
pub(super) fn drag_preview(title: SharedString, colors: Palette) -> impl IntoElement {
    div()
        .px_3()
        .py(px(7.))
        .rounded(px(radius::CONTROL_COMPACT))
        .bg(colors.float)
        .text_color(colors.text)
        .border_1()
        .border_color(colors.border_strong)
        .shadow_md()
        .text_size(px(text::BODY))
        .child(title)
}
