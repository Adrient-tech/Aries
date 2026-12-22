//! The command palette (the upstream UI's launcher, inside the Aries window): type to
//! find a command, an open tab or a built-in page, Up and Down to move, Enter
//! to run. Opened with Ctrl+Shift+P (editable in the keymap).
//!
//! the upstream UI's launcher is a separate always-on-top panel summoned by a global
//! key. A global key needs a desktop portal that Aries does not use, so the
//! palette lives in the window.

use gpui::{Context, KeyDownEvent, SharedString, Window, div, prelude::*, px};

use super::{BrowserWindow, Popup, TabId};
use crate::{
    address_target::matches_words,
    icons::{Icon, glyph},
    page_commands::shell,
    palette::{Palette, radius, text},
    ui::{menu_item, menu_panel, pop_in},
};

/// What a palette row does.
#[derive(Clone)]
pub(super) enum PaletteAction {
    Command(&'static str),
    Tab(TabId),
    Page(&'static str),
}

pub(super) struct PaletteRow {
    pub title: String,
    pub hint: Option<String>,
    pub icon: Icon,
    pub action: PaletteAction,
}

/// Built-in pages the palette can open.
const PAGES: &[(&str, &str)] = &[
    ("Open History", "aries://history/"),
    ("Open Bookmarks", "aries://bookmarks/"),
    ("Open Extensions", "aries://extensions/"),
    ("Open Passwords", "aries://passwords/"),
    ("Open Site Data and Permissions", "aries://settings/#privacy"),
    ("Open Keyboard Shortcuts", "aries://settings/#shortcuts"),
    ("Open Flags", "aries://flags/"),
    ("Open GPU Information", "aries://gpu/"),
    ("Open Crash Reports", "aries://crashes/"),
    ("Open Network Internals", "aries://net-internals/"),
    ("Open Version Information", "aries://version/"),
];

/// Commands that make no sense as palette rows (alternates of another row).
fn listed(id: &str) -> bool {
    !(id.ends_with(".alt")
        || id.ends_with(".f6")
        || id.starts_with("tab.select.")
        || id == "nav.stop"
        || id.starts_with("find.")
            && id != "find.show"
        || id == "url.complete"
        || id == "command.palette")
}

impl BrowserWindow {
    pub(super) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_shortcuts();
        self.palette.update(cx, |input, cx| {
            input.show(String::new(), cx);
            input.select_all(window, cx);
        });
        self.palette_selected = 0;
        self.popup = Some(Popup::Palette);
        cx.notify();
    }

    /// Rows for the text in the field: commands, tabs and pages whose words
    /// match, best first, at most 10.
    pub(super) fn palette_rows(&self, cx: &Context<Self>) -> Vec<PaletteRow> {
        let query = self.palette.read(cx).value().trim().to_owned();
        let mut rows: Vec<PaletteRow> = Vec::new();
        for command in shell::COMMANDS.iter().filter(|c| listed(c.id)) {
            rows.push(PaletteRow {
                title: command.title.to_owned(),
                hint: self.shortcut_hint(command.id),
                icon: Icon::Sparkles,
                action: PaletteAction::Command(command.id),
            });
        }
        for (title, url) in PAGES {
            rows.push(PaletteRow {
                title: (*title).to_owned(),
                hint: None,
                icon: Icon::Globe,
                action: PaletteAction::Page(*url),
            });
        }
        for tab in &self.tabs {
            let title = tab.title();
            rows.push(PaletteRow {
                title: format!("Switch to tab: {title}"),
                hint: Some(tab.url().chars().take(40).collect()),
                icon: Icon::Page,
                action: PaletteAction::Tab(tab.id),
            });
        }
        if query.is_empty() {
            // Without text: the commands people reach for most.
            rows.retain(|row| matches!(row.action, PaletteAction::Command(_)));
            rows.truncate(10);
            return rows;
        }
        let lower = query.to_lowercase();
        let mut found: Vec<(usize, PaletteRow)> = rows
            .into_iter()
            .filter(|row| matches_words(&row.title, &query) || row.hint.as_deref().is_some_and(|h| matches!(row.action, PaletteAction::Tab(_)) && matches_words(h, &query)))
            .map(|row| {
                let title = row.title.to_lowercase();
                // Titles that start with the text come first, then ones with
                // the text as a whole, then the rest.
                let rank = if title.starts_with(&lower) {
                    0
                } else if title.contains(&lower) {
                    1
                } else {
                    2
                };
                (rank, row)
            })
            .collect();
        found.sort_by_key(|(rank, _)| *rank);
        found.into_iter().map(|(_, row)| row).take(10).collect()
    }

    /// Enter in the palette, or a click on a row.
    pub(super) fn run_palette_row(&mut self, row: PaletteAction, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = None;
        match row {
            PaletteAction::Command(id) => {
                self.focus_page(window, cx);
                self.run_command(id, window, cx);
            }
            PaletteAction::Tab(id) => {
                self.select_tab(id, window, cx);
                self.focus_page(window, cx);
            }
            PaletteAction::Page(url) => self.open_internal(url, window, cx),
        }
        cx.notify();
    }

    pub(super) fn run_selected_palette_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.palette_rows(cx);
        let index = self.palette_selected.min(rows.len().saturating_sub(1));
        if let Some(row) = rows.into_iter().nth(index) {
            self.run_palette_row(row.action, window, cx);
        }
    }

    pub(super) fn palette_view(&self, colors: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let rows = self.palette_rows(cx);
        let selected = self.palette_selected.min(rows.len().saturating_sub(1));
        let mut panel = menu_panel("command-palette", colors)
            .top(px(96.))
            .left(px(160.))
            .right(px(160.))
            .max_w(px(640.))
            .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                view.popup = None;
                cx.notify();
            }))
            // Up and Down move the highlight; the field ignores them.
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                let length = view.palette_rows(cx).len();
                if length == 0 {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "down" => view.palette_selected = (view.palette_selected + 1) % length,
                    "up" => view.palette_selected = (view.palette_selected + length - 1) % length,
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                div()
                    .h(px(40.))
                    .mb(px(4.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(radius::CONTROL))
                    .bg(colors.field)
                    .child(glyph(Icon::Search, colors.muted))
                    .child(self.palette.clone()),
            );
        if rows.is_empty() {
            panel = panel.child(
                div()
                    .px(px(8.))
                    .py(px(10.))
                    .text_size(px(text::BODY))
                    .text_color(colors.muted)
                    .child("No matching command, tab or page"),
            );
        }
        for (index, row) in rows.into_iter().enumerate() {
            let action = row.action.clone();
            let hint = row.hint.clone();
            let item = menu_item(("palette-row", index), Some(row.icon), SharedString::from(row.title), None, colors)
                .bg(if index == selected { colors.row_active } else { colors.off })
                .when_some(hint, |item, hint| {
                    item.child(
                        div()
                            .max_w(px(220.))
                            .truncate()
                            .text_size(px(text::LABEL))
                            .text_color(colors.faint)
                            .child(hint),
                    )
                })
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.run_palette_row(action.clone(), window, cx);
                }));
            panel = panel.child(item);
        }
        pop_in(panel, "palette-in").into_any_element()
    }
}
