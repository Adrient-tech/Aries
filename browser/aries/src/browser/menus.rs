//! Floating sheets: the Aries menu, the Customize panel, the tab search
//! launcher and the page context menu. Looks follow the upstream UI's Menu
//! (shared/ui/Menu): a 22 px float sheet, 34 px rows, hairline separators.

use gpui::{
    Context, FontWeight, ObjectFit, SharedString, StyledImage, Window, div, prelude::*, px,
};

use super::{BrowserWindow, Popup, SaveTarget};
use crate::{
    host::TabCommand,
    icons::Icon,
    palette::{Palette, radius, text},
    settings::{self, AutoSource, PaletteId, ThemeMode, Wallpaper},
    ui::{self, chip, heading, icon_button, menu_item, menu_panel, pop_in, separator},
    wallpaper,
};

/// Where the web pages for these tools live (served by the engine, task T6).
pub(super) const SETTINGS_URL: &str = "aries://settings/";
pub(super) const NOTES_URL: &str = "aries://notes/";

impl BrowserWindow {
    /// The sheet for the open popup, if any.
    pub(super) fn popup(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        match self.popup.as_ref()? {
            Popup::Site => Some(self.site_panel(colors, cx)),
            Popup::Customize => Some(self.customize_panel(colors, cx)),
            Popup::Search => Some(self.search_panel(colors, cx)),
            Popup::Menu => Some(self.main_menu(colors, cx)),
            Popup::Palette => Some(self.palette_view(colors, cx)),
        }
    }

    fn popup_sheet(&self, id: &'static str, colors: Palette, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        menu_panel(id, colors).on_mouse_down_out(cx.listener(|view, _, _, cx| {
            view.popup = None;
            cx.notify();
        }))
    }

    fn main_menu(&self, colors: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let percentage = self
            .current()
            .map_or(100, |tab| (tab.zoom * 100.).round() as u32);
        let panel = self
            .popup_sheet("browser-popup", colors, cx)
            .top(px(84.))
            .right(px(8.))
            .w(px(264.))
            .max_h(px(680.))
            .overflow_y_scroll()
            .child(
                menu_item("new", Some(Icon::Add), "New tab", Some("Ctrl+T"), colors).on_click(
                    cx.listener(|view, _, window, cx| view.add_tab(None, window, cx)),
                ),
            )
            .child(
                menu_item(
                    "reopen",
                    Some(Icon::History),
                    "Reopen closed tab",
                    Some("Ctrl+Shift+T"),
                    colors,
                )
                .opacity(if self.closed.is_empty() { 0.45 } else { 1. })
                .on_click(cx.listener(|view, _, window, cx| {
                    view.popup = None;
                    view.reopen(window, cx);
                })),
            )
            .child(self.command_item("new-window", Icon::NewWindow, "New window", "window.new", colors, cx))
            .child(self.command_item("new-private", Icon::Incognito, "New private window", "window.private", colors, cx))
            .child(separator(colors))
            .child(self.command_item("open-history", Icon::History, "History", "browser.history", colors, cx))
            .child(self.command_item("open-bookmarks", Icon::Bookmark, "Bookmarks", "tool.bookmarks", colors, cx))
            .child(
                menu_item("open-downloads", Some(Icon::Download), "Downloads", Some("Ctrl+J"), colors)
                    .on_click(cx.listener(|view, _, window, cx| view.show_downloads(window, cx))),
            )
            .child(self.command_item("open-extensions", Icon::Puzzle, "Extensions", "browser.extensions", colors, cx))
            .child(separator(colors))
            .child(self.command_item("find", Icon::Search, "Find in page", "find.show", colors, cx))
            .child(self.command_item("save-page", Icon::Download, "Save page as…", "page.save", colors, cx))
            .child(self.command_item("print-page", Icon::Page, "Print…", "page.print", colors, cx))
            .child(self.command_item("view-source", Icon::Link, "View page source", "page.source", colors, cx))
            .child(self.command_item("devtools", Icon::Info, "Developer tools", "page.devtools", colors, cx))
            .child(self.command_item("reader", Icon::Page, "Reader mode", "page.reader", colors, cx))
            .child(self.command_item(
                "split",
                Icon::SidebarRight,
                if self.split_showing() { "Close split view" } else { "Split view" },
                "tab.split",
                colors,
                cx,
            ))
            .when(self.split_showing(), |menu| {
                menu.child(self.command_item("split-swap", Icon::Layers, "Swap split sides", "tab.split.swap", colors, cx))
            })
            .child(self.command_item("mute", Icon::Mic, "Mute or unmute tab", "tab.mute", colors, cx))
            .child(self.command_item("palette", Icon::Sparkles, "Command palette", "command.palette", colors, cx))
            .child(self.command_item("open-library", Icon::Folder, "Library", "browser.library", colors, cx))
            .child(self.command_item("open-time", Icon::Clock, "Time", "browser.time", colors, cx))
            .child(self.command_item("open-tasks", Icon::Tick, "Tasks", "browser.tasks", colors, cx))
            .child(self.command_item("open-passwords", Icon::Lock, "Passwords", "browser.passwords", colors, cx))
            .child(self.command_item("open-media", Icon::Layers, "Media", "tool.media", colors, cx))
            .child(self.command_item("restore-session", Icon::History, "Restore previous session", "session.restore", colors, cx))
            .child(
                menu_item("open-notes", Some(Icon::Note), "Notes", None, colors).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.popup = None;
                        view.add_tab(Some(NOTES_URL.to_owned()), window, cx);
                    }),
                ),
            )
            .child(
                menu_item("open-ai", Some(Icon::Sparkles), "Aries AI", None, colors).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.popup = None;
                        view.toggle_ai(window, cx);
                    }),
                ),
            )
            .child(separator(colors))
            .child(
                div()
                    .h(px(ui::MENU_ROW))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(crate::icons::glyph(Icon::Zoom, colors.label))
                            .child("Zoom"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                icon_button("zoom-out", Icon::Remove, "Zoom out", true, colors)
                                    .on_click(cx.listener(|view, _, _, cx| view.change_zoom(-1, cx))),
                            )
                            .child(
                                div()
                                    .id("zoom-reset")
                                    .w(px(48.))
                                    .h(px(28.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(radius::CONTROL_COMPACT))
                                    .text_size(px(text::LABEL))
                                    .cursor_pointer()
                                    .hover_style(move |style| style.bg(colors.hover))
                                    .on_click(cx.listener(|view, _, _, cx| view.change_zoom(0, cx)))
                                    .child(format!("{percentage}%")),
                            )
                            .child(
                                icon_button("zoom-in", Icon::Add, "Zoom in", true, colors)
                                    .on_click(cx.listener(|view, _, _, cx| view.change_zoom(1, cx))),
                            ),
                    ),
            )
            .child(separator(colors))
            .child(
                menu_item("customize", Some(Icon::Paint), "Customize Aries", None, colors).on_click(
                    cx.listener(|view, _, _, cx| {
                        view.popup = Some(Popup::Customize);
                        cx.notify();
                    }),
                ),
            )
            .child(
                menu_item("open-settings", Some(Icon::Settings), "Settings", None, colors).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.popup = None;
                        view.add_tab(Some(SETTINGS_URL.to_owned()), window, cx);
                    }),
                ),
            )
            .child(separator(colors))
            .child(
                menu_item("quit", Some(Icon::Close), "Quit Aries", Some("Ctrl+Q"), colors)
                    .on_click(|_, _, cx| cx.quit()),
            );
        pop_in(panel, "main-menu-in").into_any_element()
    }

    /// A menu row that runs a browser command and shows its current shortcut.
    fn command_item(
        &self,
        id: &'static str,
        symbol: Icon,
        label: &'static str,
        command: &'static str,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let hint = self.shortcut_hint(command);
        menu_item(id, Some(symbol), label, None, colors)
            .when_some(hint, |row, hint| {
                row.child(div().text_size(px(text::LABEL)).text_color(colors.faint).child(hint))
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                view.popup = None;
                view.run_command(command, window, cx);
            }))
    }

    fn customize_panel(&self, colors: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let panel = self
            .popup_sheet("browser-popup", colors, cx)
            .top(px(84.))
            .right(px(8.))
            .w(px(344.))
            .max_h(px(560.))
            .overflow_y_scroll()
            .child(
                div()
                    .px(px(8.))
                    .py(px(6.))
                    .text_size(px(text::BODY))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Customize Aries"),
            )
            .child(self.appearance_controls(colors, cx));
        pop_in(panel, "customize-in").into_any_element()
    }

    /// Theme, colors and wallpaper choices.
    pub(super) fn appearance_controls(&self, colors: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let current = settings::get();
        let modes = [
            (ThemeMode::System, "System"),
            (ThemeMode::Light, "Light"),
            (ThemeMode::Dark, "Dark"),
        ];
        // A segmented control: the chosen mode is a plate inside a sunken track.
        let mode_row = div()
            .mx(px(8.))
            .p(px(3.))
            .flex()
            .gap(px(2.))
            .rounded(px(radius::CONTROL))
            .bg(colors.fill)
            .children(modes.into_iter().map(|(mode, label)| {
                chip(("theme", mode as usize), label, current.theme == mode, colors)
                    .flex_1()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.apply_appearance(|s| s.theme = mode, window, cx)
                    }))
            }));
        let swatches = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .px(px(8.))
            .py(px(4.))
            .children(PaletteId::ALL.into_iter().enumerate().map(|(index, id)| {
                let selected = current.palette == id;
                div()
                    .id(("palette", index))
                    .size(px(28.))
                    .rounded_full()
                    .bg(Palette::swatch(id, colors.dark))
                    .border_2()
                    .border_color(if selected { colors.text } else { colors.float })
                    .cursor_pointer()
                    .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(id.label())).into())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.apply_appearance(|s| s.palette = id, window, cx)
                    }))
            }));

        // Photos shipped with Aries, as a grid of previews.
        let photos = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .px(px(8.))
            .children(wallpaper::BUNDLED.iter().enumerate().filter_map(|(index, (_, title, _))| {
                let thumb = wallpaper::bundled_thumb(index)?;
                let title: &'static str = *title;
                let selected = current.wallpaper == Wallpaper::Bundled(index as u8);
                Some(
                    div()
                        .id(("photo", index))
                        .w(px(98.))
                        .h(px(62.))
                        .rounded(px(radius::CONTROL_COMPACT))
                        .overflow_hidden()
                        .border_2()
                        .border_color(if selected { colors.text } else { colors.off })
                        .cursor_pointer()
                        .tooltip(move |_, cx| cx.new(|_| ui::Tooltip(title)).into())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.set_bundled(index as u8, window, cx)
                        }))
                        .child(
                            gpui::img(thumb)
                                .size_full()
                                .object_fit(ObjectFit::Cover),
                        ),
                )
            }));
        let walls = [
            (Wallpaper::Mountain, "Aries mountain"),
            (Wallpaper::Plain, "Plain color"),
            (Wallpaper::Auto(AutoSource::Bing), "Bing photos, change every hour"),
            (Wallpaper::Auto(AutoSource::Picsum), "Picsum photos, change every hour"),
        ];
        let wall_rows = div().flex().flex_col().children(walls.into_iter().enumerate().map(
            |(index, (wall, label))| {
                menu_item(
                    ("wallpaper", index),
                    (current.wallpaper == wall).then_some(Icon::Tick),
                    label,
                    None,
                    colors,
                )
                .on_click(cx.listener(move |view, _, window, cx| view.set_wallpaper(wall, window, cx)))
            },
        ));
        let custom = menu_item(
            "wallpaper-custom",
            (current.wallpaper == Wallpaper::Custom).then_some(Icon::Tick),
            "Choose an image...",
            None,
            colors,
        )
        .on_click(cx.listener(|view, _, window, cx| view.choose_wallpaper(window, cx)));
        let mut panel = div()
            .flex()
            .flex_col()
            .child(heading("Theme", colors))
            .child(mode_row)
            .child(heading("Colors", colors))
            .child(swatches)
            .child(heading("New tab wallpaper", colors))
            .child(photos)
            .child(div().h(px(6.)))
            .child(wall_rows)
            .child(custom);
        if let Wallpaper::Auto(source) = current.wallpaper {
            panel = panel.child(
                menu_item("wallpaper-now", Some(Icon::Reload), "Change photo now", None, colors)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.refresh_wallpaper(source, window, cx)
                    })),
            );
        }
        if let Wallpaper::Bundled(index) = current.wallpaper
            && let Some((_, title, author)) = wallpaper::BUNDLED.get(usize::from(index))
        {
            panel = panel.child(
                div()
                    .px(px(8.))
                    .pt(px(6.))
                    .text_size(px(text::CAPTION))
                    .text_color(colors.faint)
                    .child(format!("{title} by {author} (CC0)")),
            );
        }
        panel
    }

    // ---- tab search launcher (the upstream UI TabSwitcher / launcher) ----

    /// Opens the launcher and focuses its input.
    pub(super) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| {
            input.show(String::new(), cx);
            input.select_all(window, cx);
        });
        self.popup = Some(Popup::Search);
        cx.notify();
    }

    /// Open tabs that match the launcher's text: (tab id, title, url).
    fn search_matches(&self, cx: &Context<Self>) -> Vec<(super::TabId, String, String)> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.tabs
            .iter()
            .map(|tab| (tab.id, tab.title(), tab.url().to_owned()))
            .filter(|(_, title, url)| {
                query.is_empty()
                    || title.to_lowercase().contains(&query)
                    || url.to_lowercase().contains(&query)
            })
            .take(8)
            .collect()
    }

    /// Enter in the launcher: the first matching tab, else the text as an address.
    pub(super) fn run_search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.search_matches(cx).into_iter().next();
        let text = text.trim().to_owned();
        self.popup = None;
        if !text.is_empty() {
            match first {
                Some((id, _, _)) => self.select_tab(id, window, cx),
                None => self.add_tab(Some(text), window, cx),
            }
        }
        cx.notify();
    }

    fn search_panel(&self, colors: Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let query = self.search.read(cx).value().trim().to_owned();
        let rows = self.search_matches(cx);
        let mut panel = self
            .popup_sheet("browser-popup", colors, cx)
            .top(px(96.))
            .left(px(160.))
            .right(px(160.))
            .max_w(px(640.))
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
                    .child(crate::icons::glyph(Icon::Search, colors.muted))
                    .child(self.search.clone()),
            );
        for (index, (id, title, url)) in rows.into_iter().enumerate() {
            let current = id == self.active;
            panel = panel.child(
                menu_item(
                    ("search-tab", index),
                    Some(Icon::Globe),
                    SharedString::from(if title.is_empty() { url } else { title }),
                    current.then_some("Current"),
                    colors,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.popup = None;
                    view.select_tab(id, window, cx);
                })),
            );
        }
        if !query.is_empty() {
            let target = query.clone();
            panel = panel.child(separator(colors)).child(
                menu_item(
                    "search-web",
                    Some(Icon::Search),
                    format!("Search or open \"{query}\""),
                    None,
                    colors,
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.popup = None;
                    view.add_tab(Some(target.clone()), window, cx);
                })),
            );
        }
        pop_in(panel, "search-in").into_any_element()
    }

    // ---- page context menu ----

    pub(super) fn context_menu_view(
        &self,
        colors: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let (position, target) = self.context_menu.clone()?;
        let engine = settings::get().search_engine;
        let selection = target.selection.clone();
        let page_url = self.current().map(|tab| tab.url().to_owned()).unwrap_or_default();
        // Keep the sheet inside the window: estimate its height from the rows.
        let inspect_point = self.active_surface().read(cx).css_point(position);
        let rows = 9
            + usize::from(target.link.is_some()) * 2
            + usize::from(target.image.is_some()) * 2
            + usize::from(selection.is_some()) * 2
            + usize::from(target.editable);
        let size = window.viewport_size();
        let left = position.x.min(size.width - px(248.)).max(px(4.));
        let top = position
            .y
            .min(size.height - px(rows as f32 * ui::MENU_ROW + 24.))
            .max(px(4.));
        let mut menu = menu_panel("context-menu", colors)
            .left(left)
            .top(top)
            .w(px(240.))
            .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                view.context_menu = None;
                cx.notify();
            }));
        if let Some(link) = target.link.clone() {
            let open = link.clone();
            let save_link = link.clone();
            menu = menu
                .child(
                    menu_item("ctx-open-link", Some(Icon::NewWindow), "Open link in new tab", None, colors)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.context_menu = None;
                            view.add_tab(Some(open.clone()), window, cx);
                        })),
                )
                .child(
                    menu_item("ctx-copy-link", Some(Icon::Link), "Copy link address", None, colors)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.context_menu = None;
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
                            cx.notify();
                        })),
                )
                .child(
                    menu_item("ctx-save-link", Some(Icon::Download), "Save link as…", None, colors)
                        .on_click(cx.listener({
                            let link = save_link.clone();
                            move |view, _, _, cx| {
                                view.context_menu = None;
                                view.save_target(SaveTarget::Link(link.clone()), cx);
                            }
                        })),
                )
                .child(separator(colors));
        }
        if let Some(image) = target.image.clone() {
            let open = image.clone();
            let save_image = image.clone();
            menu = menu
                .child(
                    menu_item("ctx-open-image", Some(Icon::Image), "Open image in new tab", None, colors)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.context_menu = None;
                            view.add_tab(Some(open.clone()), window, cx);
                        })),
                )
                .child(
                    menu_item("ctx-copy-image", Some(Icon::Link), "Copy image address", None, colors)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.context_menu = None;
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(image.clone()));
                            cx.notify();
                        })),
                )
                .child(
                    menu_item("ctx-save-image", Some(Icon::Download), "Save image as…", None, colors)
                        .on_click(cx.listener({
                            let image = save_image.clone();
                            move |view, _, _, cx| {
                                view.context_menu = None;
                                view.save_target(SaveTarget::Image(image.clone()), cx);
                            }
                        })),
                )
                .child(separator(colors));
        }
        if let Some(selection) = selection {
            let copy = selection.clone();
            let short: String = selection.chars().take(24).collect();
            let label = if selection.chars().count() > 24 {
                format!("Search {} for \"{short}...\"", engine.label())
            } else {
                format!("Search {} for \"{short}\"", engine.label())
            };
            menu = menu
                .child(
                    menu_item("ctx-copy", Some(Icon::Copy), "Copy", Some("Ctrl+C"), colors)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.context_menu = None;
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
                            cx.notify();
                        })),
                )
                .child(
                    menu_item("ctx-search", Some(Icon::Search), label, None, colors).on_click(
                        cx.listener(move |view, _, window, cx| {
                            view.context_menu = None;
                            if let Ok(mut url) = url::Url::parse(engine.search_url()) {
                                url.query_pairs_mut().append_pair("q", &selection);
                                view.add_tab(Some(url.to_string()), window, cx);
                            }
                        }),
                    ),
                )
                .child(separator(colors));
        }
        if target.editable {
            menu = menu
                .child(
                    menu_item("ctx-paste", Some(Icon::Copy), "Paste", Some("Ctrl+V"), colors)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.context_menu = None;
                            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                                view.send(TabCommand::InsertText(text));
                            }
                            cx.notify();
                        })),
                )
                .child(separator(colors));
        }
        menu = menu
            .child(
                menu_item("ctx-back", Some(Icon::Back), "Back", Some("Alt+Left"), colors).on_click(
                    cx.listener(|view, _, _, cx| {
                        view.context_menu = None;
                        view.send(TabCommand::History(-1));
                        cx.notify();
                    }),
                ),
            )
            .child(
                menu_item("ctx-forward", Some(Icon::Forward), "Forward", Some("Alt+Right"), colors)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.context_menu = None;
                        view.send(TabCommand::History(1));
                        cx.notify();
                    })),
            )
            .child(
                menu_item("ctx-reload", Some(Icon::Reload), "Reload", Some("Ctrl+R"), colors).on_click(
                    cx.listener(|view, _, _, cx| {
                        view.context_menu = None;
                        view.send(TabCommand::Navigate(None));
                        cx.notify();
                    }),
                ),
            )
            .child(separator(colors))
            .child(
                menu_item("ctx-copy-url", Some(Icon::Link), "Copy page address", None, colors)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.context_menu = None;
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(page_url.clone()));
                        cx.notify();
                    })),
            )
            .child(separator(colors))
            .child(
                menu_item("ctx-reader", Some(Icon::Page), "Reader mode", None, colors).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.context_menu = None;
                        view.run_command("page.reader", window, cx);
                        cx.notify();
                    }),
                ),
            )
            .child(
                menu_item("ctx-source", Some(Icon::Link), "View page source", Some("Ctrl+U"), colors).on_click(
                    cx.listener(|view, _, window, cx| {
                        view.context_menu = None;
                        view.run_command("page.source", window, cx);
                        cx.notify();
                    }),
                ),
            )
            .child(
                menu_item("ctx-inspect", Some(Icon::Info), "Inspect", Some("Ctrl+Shift+I"), colors).on_click(
                    cx.listener(move |view, _, _, cx| {
                        view.context_menu = None;
                        view.inspect_element(inspect_point);
                        cx.notify();
                    }),
                ),
            );
        Some(pop_in(menu, "context-menu-in").into_any_element())
    }
}
