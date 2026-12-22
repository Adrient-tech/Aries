use std::rc::Rc;

use aries_core::page::RendererPopupDisposition;
use gpui::{
    App, Context, DragMoveEvent, Entity, FontWeight, MouseButton, Render, ScrollHandle,
    SharedString, Subscription, Window, actions, div, prelude::*, px,
};
use tokio::sync::mpsc;

use self::{commands::Shortcuts, find_bar::FindState};

mod command_palette; // W13: Ctrl+Shift+P palette
mod commands; // W13: shortcuts and browser commands (run_command)
mod find_bar; // W13: find in page
mod menus;
mod tab_strip;
mod toolbar;
// W11: bookmark bar and star, library (history, sessions, spaces), tab groups
pub mod bookmark_bar;
pub mod library;
pub mod tab_groups;
// W12: password, address and card prompts
pub mod password_prompt;
// W15: permission prompt bubble, site panel, reader mode, media dock, mini player, split view
pub mod media_center;
mod devtools_glue;
pub use devtools_glue::install as install_devtools;
mod extension_glue;
pub use extension_glue::install as install_extensions;
mod overlays;
mod print_preview; // print dialog with live preview
pub use overlays::{ChooserDevice, choose_device, device_kind_label, install_platform_prompts, install_prompt_notifier};
pub mod mini_player;
pub mod permission_prompt;
pub mod reader;
pub mod site_panel;
pub mod split_view;
mod split_glue; // split view: second surface, focus, drag to split

use crate::{
    address::{Address, AddressEvent, AddressSuggestion, is_special},
    address_target::{self, address_target},
    ai_panel::{AiPanel, AiPanelEvent, PageContext},
    download_page::{self, DownloadsPage},
    host::{BrowserEvent, BrowserHost, ContextTarget, TabCommand, TabConnection, TabState},
    icons::{Icon, glyph},
    page_commands::shell,
    palette::{Palette, radius, text},
    settings::{self, AutoSource, Settings, Wallpaper},
    start_page,
    surface::{AriesSurface, SurfaceEvent},
    wallpaper,
};

actions!(
    browser,
    [
        NewTab,
        CloseTab,
        ReopenTab,
        FocusAddress,
        ShowDownloads,
        Reload,
        GoBack,
        GoForward,
        NextTab,
        PreviousTab,
        ZoomIn,
        ZoomOut,
        ResetZoom,
        SearchTabs,
        ToggleAi,
        Quit
    ]
);

type TabId = u64;

struct Tab {
    id: TabId,
    connection: Option<TabConnection>,
    state: TabState,
    zoom: f64,
    show_new_tab_page: bool,
    page_focus: bool,
    /// An extension's background page: runs like a tab but is not listed.
    hidden: bool,
}

impl Tab {
    fn title(&self) -> String {
        if self.connection.is_none() {
            return "Downloads".to_owned();
        }
        match self.state.navigation.as_ref() {
            Some(nav) if !nav.title.is_empty() => nav.title.clone(),
            Some(nav) if nav.url.as_str() != "about:blank" => {
                nav.url.host_str().unwrap_or(nav.url.as_str()).to_owned()
            }
            _ => "New tab".to_owned(),
        }
    }

    fn url(&self) -> &str {
        if self.connection.is_none() {
            return download_page::URL;
        }
        self.state
            .navigation
            .as_ref()
            .map_or("about:blank", |nav| nav.url.as_str())
    }
}

struct DraggedTab {
    id: TabId,
    title: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_window(window.appearance());
        tab_strip::drag_preview(self.title.clone(), colors)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SaveTarget {
    /// An image the pointer was over; saved as the image resource itself.
    Image(String),
    /// A link target; saved as the file it resolves to.
    Link(String),
}

#[derive(PartialEq, Eq)]
enum Popup {
    Menu,
    Site,
    Customize,
    Search,
    /// The command palette (`command_palette.rs`).
    Palette,
}

pub struct BrowserWindow {
    host: Rc<BrowserHost>,
    /// This window's number in the host (0 is the first window). Its tabs
    /// and their events belong to it.
    window_id: u64,
    /// `permission_prompt::saved_revision()` last pushed to the tabs
    /// (`u64::MAX`: push again).
    permission_revision: u64,
    surface: Entity<AriesSurface>,
    address: Entity<Address>,
    /// Input of the tab search launcher.
    search: Entity<Address>,
    downloads: Entity<DownloadsPage>,
    /// The AI agent panel on the right side of the window.
    ai: Entity<AiPanel>,
    ai_open: bool,
    /// Width of the AI panel in logical pixels while open.
    ai_width: f32,
    ai_width_dirty: bool,
    tabs: Vec<Tab>,
    active: TabId,
    next_id: TabId,
    closed: Vec<Option<String>>,
    popup: Option<Popup>,
    /// Open right-click menu: window position and what was under the cursor.
    context_menu: Option<(gpui::Point<gpui::Pixels>, ContextTarget)>,
    /// Open right-click menu of a tab: window position and the tab.
    tab_menu: Option<(gpui::Point<gpui::Pixels>, TabId)>,
    displayed_address: String,
    tab_scroll: ScrollHandle,
    // ---- W13: shell ----
    /// Input of the find bar and the bar's state.
    find: Entity<Address>,
    find_state: FindState,
    /// Input of the command palette, and the highlighted row.
    palette: Entity<Address>,
    palette_selected: usize,
    /// Shortcut lookup built from the keymap (`commands.rs`).
    shortcuts: Shortcuts,
    /// Work a page-script answer left for the window (it has no `Window`).
    pending_source: Option<String>,
    /// Site on screen and when it was last counted for the Time page.
    time_mark: std::cell::RefCell<Option<(String, std::time::Instant)>>,
    // ---- split view (`browser/split_glue.rs`) ----
    /// The two tabs shown side by side, kept while both tabs live.
    split: Option<split_view::SplitView>,
    /// The right-hand page surface; created with the first split.
    split_surface: Option<Entity<AriesSurface>>,
    split_events: Option<gpui::Subscription>,
    /// The tabs the two surfaces show now.
    main_bound: Option<TabId>,
    side_bound: Option<TabId>,
    pending_html_save: Option<String>,
    /// The print dialog and the settings of the last print.
    print: print_preview::PrintState,
    /// This window runs a private profile (deleted when it closes).
    private: bool,
    // ---- W11: tab organisation ----
    /// Pinned tabs, groups, spaces and essentials (`tab_groups.rs`).
    org: tab_groups::TabOrg,
    // ---- W12: passwords ----
    passwords: std::collections::HashMap<TabId, password_prompt::TabPasswords>,
    password_ui: Option<password_prompt::PasswordUi>,
    // ---- W15: media dock and mini player ----
    media: media_center::MediaCenter,
    mini: mini_player::MiniPlayer,
    media_dock_open: bool,
    // ---- Fullscreen API ----
    /// The tab whose page is fullscreen (`element.requestFullscreen()`): the
    /// tab strip, toolbar and bookmark bar are hidden while it is set.
    page_fullscreen: Option<TabId>,
    /// The window was made fullscreen for the page (and is restored after).
    fullscreen_by_page: bool,
    /// When the window was asked to go fullscreen: window managers apply it
    /// a little later, so "left fullscreen" is not read before a second.
    fullscreen_entered_at: Option<std::time::Instant>,
    _find_events: Subscription,
    _find_updates: Subscription,
    _palette_events: Subscription,
    _palette_updates: Subscription,
    _key_interceptor: Subscription,
    // ---- end W13 ----
    _address_events: Subscription,
    _surface_events: Subscription,
    _address_updates: Subscription,
    _search_events: Subscription,
    _search_updates: Subscription,
    _ai_events: Subscription,
}

/// Drag payload of the handle between the page and the AI panel.
struct AiResize;

impl Render for AiResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl BrowserWindow {
    pub fn new(
        host: Rc<BrowserHost>,
        host_events: mpsc::UnboundedReceiver<BrowserEvent>,
        initial_url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_in_window(host, host_events, initial_url, 0, window, cx)
    }

    /// A window with its own number in the host (`BrowserHost::new_window`);
    /// `new` is window 0.
    pub fn new_in_window(
        host: Rc<BrowserHost>,
        mut host_events: mpsc::UnboundedReceiver<BrowserEvent>,
        initial_url: Option<String>,
        window_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address = cx.new(Address::new);
        // Every change of the address text recomputes the answer, @scope and
        // keyword rows shown with the suggestions.
        let address_updates = cx.observe(&address, |browser, _, cx| browser.refresh_address_extras(cx));
        let surface = cx.new(|cx| AriesSurface::new(window, cx));
        let search = cx.new(|cx| Address::with_placeholder("Search tabs or the web", cx));
        let search_updates = cx.observe(&search, |_, _, cx| cx.notify());
        let search_events = cx.subscribe_in(&search, window, |browser, _, event, window, cx| {
            match event {
                AddressEvent::Submit(text) => browser.run_search(text, window, cx),
                AddressEvent::Cancel => {
                    browser.popup = None;
                    browser.focus_page(window, cx);
                    cx.notify();
                }
            }
        });
        // ---- W13: find bar, command palette, key interceptor ----
        let find = cx.new(|cx| Address::with_placeholder("Find in page", cx));
        let find_updates = cx.observe_in(&find, window, |browser, _, window, cx| {
            browser.find_text_changed(window, cx);
            cx.notify();
        });
        let find_events = cx.subscribe_in(&find, window, |browser, _, event, window, cx| match event {
            AddressEvent::Submit(_) => browser.find_step(1, window, cx),
            AddressEvent::Cancel => browser.close_find(window, cx),
        });
        let palette = cx.new(|cx| Address::with_placeholder("Type a command, tab or page", cx));
        let palette_updates = cx.observe_in(&palette, window, |browser, _, _, cx| {
            // New text: start again at the first row.
            browser.palette_selected = 0;
            cx.notify();
        });
        let palette_events = cx.subscribe_in(&palette, window, |browser, _, event, window, cx| match event {
            AddressEvent::Submit(_) => browser.run_selected_palette_row(window, cx),
            AddressEvent::Cancel => {
                browser.popup = None;
                browser.focus_page(window, cx);
                cx.notify();
            }
        });
        // Shortcuts are read from the keymap and matched here, before any
        // widget sees the key (see `commands.rs`).
        let this = cx.entity().downgrade();
        let key_interceptor = cx.intercept_keystrokes(move |event, window, cx| {
            let Some(view) = this.upgrade() else { return };
            let handled = view.update(cx, |browser, cx| {
                browser.handle_keystroke(&event.keystroke, window, cx)
            });
            if handled {
                cx.stop_propagation();
            }
        });
        // Commands asked for by pages (`aries_command`) and work left by page
        // script answers are picked up a few times a second.
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let alive = cx.update(|window, cx| {
                    view.update(cx, |browser, cx| {
                        browser.run_queued_commands(window, cx);
                        // The window manager (or a second F11) left fullscreen.
                        if browser.page_fullscreen.is_some()
                            && browser.fullscreen_by_page
                            && browser
                                .fullscreen_entered_at
                                .is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(1))
                            && !window.is_fullscreen()
                        {
                            browser.fullscreen_by_page = false;
                            browser.leave_page_fullscreen(true, window, cx);
                        }
                        browser.finish_pending(window, cx);
                        browser.sync_permission_overrides();
                    })
                });
                if !matches!(alive, Ok(Ok(()))) {
                    break;
                }
            }
        })
        .detach();
        // ---- end W13 ----
        let ai = cx.new(|cx| AiPanel::new(window, cx));
        let ai_events = cx.subscribe_in(&ai, window, |browser, _, event, window, cx| match event {
            AiPanelEvent::Close => browser.set_ai(false, window, cx),
        });
        let saved = settings::get();
        let downloads = cx.new(|cx| DownloadsPage::new(host.downloads.clone(), cx));
        cx.spawn_in(window, async move |view, cx| {
            while let Some(event) = host_events.recv().await {
                if cx
                    .update(|window, cx| {
                        view.update(cx, |browser, cx| {
                            browser.receive_host_event(event, window, cx)
                        })
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        {
            let mut page_ops = crate::ai_backend::page_ops_for(window_id);
            cx.spawn_in(window, async move |view, cx| {
                while let Some(op) = page_ops.recv().await {
                    if cx
                        .update(|window, cx| {
                            view.update(cx, |browser, cx| browser.serve_ai_page_op(op, window, cx))
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        {
            let mut page_events = crate::internal_pages::ui_events_for(window_id);
            cx.spawn_in(window, async move |view, cx| {
                while let Some(event) = page_events.recv().await {
                    if cx
                        .update(|window, cx| {
                            view.update(cx, |browser, cx| {
                                browser.receive_page_event(event, window, cx)
                            })
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        let address_events =
            cx.subscribe_in(
                &address,
                window,
                |browser, _, event, window, cx| match event {
                    AddressEvent::Submit(input) => browser.open_address(input, window, cx),
                    AddressEvent::Cancel => {
                        browser.update_address(true, window, cx);
                        browser.focus_page(window, cx);
                    }
                },
            );
        let surface_events = cx.subscribe_in(
            &surface,
            window,
            |browser, source, event: &SurfaceEvent, window, cx| {
                browser.surface_event(source, event, window, cx)
            },
        );
        // Events of a window's tabs go to it; popups of in-process pages go to
        // the window that is in front.
        cx.observe_window_activation(window, move |browser, window, _| {
            if window.is_window_active() {
                browser.host.set_active_window(browser.window_id);
                crate::ai_backend::set_active_window(browser.window_id);
                crate::internal_pages::set_active_window(browser.window_id);
            }
        })
        .detach();
        // A system light/dark change reaches the pages without a reload.
        cx.observe_window_appearance(window, |browser, window, _| {
            browser.push_color_scheme(window);
        })
        .detach();
        // The window is gone: its tabs' events go back to window 0.
        let closing_host = Rc::clone(&host);
        cx.on_release(move |_, _| {
            closing_host.close_window(window_id);
            crate::ai_backend::release_window(window_id);
            crate::internal_pages::release_window(window_id);
        })
            .detach();
        let mut view = Self {
            host,
            window_id,
            permission_revision: u64::MAX,
            surface,
            address,
            search,
            downloads,
            ai,
            ai_open: saved.ai_panel_open,
            ai_width: saved.ai_panel_width as f32,
            ai_width_dirty: false,
            page_fullscreen: None,
            fullscreen_by_page: false,
            fullscreen_entered_at: None,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            closed: Vec::new(),
            popup: None,
            context_menu: None,
            tab_menu: None,
            displayed_address: String::new(),
            tab_scroll: ScrollHandle::new(),
            find,
            find_state: FindState::default(),
            palette,
            palette_selected: 0,
            shortcuts: Shortcuts::default(),
            pending_source: None,
            time_mark: std::cell::RefCell::new(None),
            split: None,
            split_surface: None,
            split_events: None,
            main_bound: None,
            side_bound: None,
            pending_html_save: None,
            print: Default::default(),
            private: shell::is_private(),
            org: tab_groups::TabOrg::new(),
            passwords: std::collections::HashMap::new(),
            password_ui: None,
            media: media_center::MediaCenter::default(),
            mini: mini_player::MiniPlayer::default(),
            media_dock_open: false,
            _find_events: find_events,
            _find_updates: find_updates,
            _palette_events: palette_events,
            _palette_updates: palette_updates,
            _key_interceptor: key_interceptor,
            _address_events: address_events,
            _surface_events: surface_events,
            _address_updates: address_updates,
            _search_events: search_events,
            _search_updates: search_updates,
            _ai_events: ai_events,
        };

        view.sync_shortcuts();
        view.add_tab(initial_url, window, cx);
        view.push_color_scheme(window);
        view.start_library(window, cx);
        Self::start_password_poll(window, cx);
        view.start_media_poll(window, cx);
        view.start_devtools_poll(window, cx);
        view
    }

    /// The color scheme pages get: what the window shows.
    fn page_color_scheme(window: &Window) -> Option<bool> {
        Some(crate::palette::is_dark(window.appearance()))
    }

    /// Sends the window's color scheme to every page: `prefers-color-scheme`
    /// changes and pages get `change` events, with no reload.
    fn push_color_scheme(&self, window: &Window) {
        let scheme = Self::page_color_scheme(window);
        for tab in &self.tabs {
            if let Some(connection) = tab.connection.as_ref() {
                let _ = connection.commands.send(TabCommand::ColorScheme(scheme));
            }
        }
    }

    /// Pushes the saved site permission decisions to every page when they
    /// changed, and to new pages.
    fn sync_permission_overrides(&mut self) {
        let revision = permission_prompt::saved_revision();
        if revision == self.permission_revision {
            return;
        }
        self.permission_revision = revision;
        let entries: Vec<(String, String, String)> = permission_prompt::engine_overrides()
            .into_iter()
            .filter_map(|saved| {
                let permission = saved.permission.as_str()?.to_owned();
                Some((saved.origin?, permission, saved.setting))
            })
            .collect();
        for tab in &self.tabs {
            if let Some(connection) = tab.connection.as_ref() {
                let _ = connection
                    .commands
                    .send(TabCommand::PermissionOverrides(entries.clone()));
            }
        }
    }

    /// The bar over the page while its process does not answer.
    fn unresponsive_bar(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let tab = self.current().filter(|tab| tab.state.unresponsive)?;
        let id = tab.id;
        let button = |name: &'static str, label: &'static str| {
            div()
                .id(name)
                .h(px(28.))
                .px(px(12.))
                .flex()
                .items_center()
                .rounded(px(radius::CONTROL))
                .bg(colors.row_active)
                .text_size(px(text::BODY))
                .cursor_pointer()
                .hover_style(move |style| style.bg(colors.hover))
                .child(label)
        };
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(44.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(10.))
                .bg(colors.toolbar)
                .border_b_1()
                .border_color(colors.border)
                .child(crate::icons::sized(Icon::Alert, colors.faint, 18.))
                .child(div().flex_1().child("Page unresponsive"))
                .child(
                    button("unresponsive-wait", "Wait")
                        .on_click(cx.listener(|view, _, _, _| view.send(TabCommand::WaitForPage))),
                )
                .child(
                    button("unresponsive-close", "Close page")
                        .on_click(cx.listener(move |view, _, window, cx| view.close_tab(id, window, cx))),
                ),
        )
    }

    fn current(&self) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == self.active)
    }

    fn send(&self, command: TabCommand) {
        if let Some(connection) = self.current().and_then(|tab| tab.connection.as_ref()) {
            let _ = connection.commands.send(command);
        }
    }

    /// "Save image as…" / "Save link as…": the download runs behind the tab's
    /// engine client, which is the only place that has the page's cookies.
    pub(super) fn save_target(&mut self, target: SaveTarget, cx: &mut Context<Self>) {
        let url = match target {
            SaveTarget::Image(url) | SaveTarget::Link(url) => url,
        };
        let document = self
            .current()
            .map(|tab| tab.url().to_owned())
            .filter(|url| !url.is_empty());
        self.send(TabCommand::SaveResource { url, document });
        cx.notify();
    }

    fn add_tab(&mut self, url: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if url.as_deref().is_some_and(download_page::is_downloads_url) {
            self.show_downloads(window, cx);
            return;
        }
        let connection = match self.host.open_tab_in(Some(self.window_id)) {
            Ok(connection) => connection,
            Err(error) => {
                eprintln!("Could not open tab: {error}");
                return;
            }
        };
        let new_tab_page = url.is_none();
        let url = url.or_else(crate::start_page::start_page_url);
        self.attach_tab(
            connection,
            RendererPopupDisposition::Foreground,
            url.is_none(),
            window,
            cx,
        );
        if let Some(url) = url {
            self.open_address(&url, window, cx);
            if new_tab_page {
                self.focus_address(window, cx);
            }
        }
    }

    /// W20: the tab whose page runs in a renderer process under `key`.
    fn remote_tab(&self, key: u64) -> Option<TabId> {
        self.tabs.iter().find_map(|tab| {
            let connection = tab.connection.as_ref()?;
            (connection.remote_key == Some(key)).then_some(tab.id)
        })
    }

    fn receive_host_event(
        &mut self,
        event: BrowserEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            BrowserEvent::Popup(popup) => {
                if popup
                    .auxiliary_window
                    .as_ref()
                    .is_some_and(|window| window.is_closed())
                {
                    return;
                }
                let existing = popup.browsing_context_name.as_ref().and_then(|name| {
                    self.tabs.iter().find_map(|tab| {
                        let connection = tab.connection.as_ref()?;
                        (connection.window_identity.name() == name).then_some(tab.id)
                    })
                });
                if let Some(id) = existing {
                    if popup.navigation_requested
                        && popup.disposition != RendererPopupDisposition::Background
                    {
                        self.select_tab(id, window, cx);
                    }
                } else if popup.pending_auxiliary_page.is_some() {
                    let disposition = popup.disposition;
                    match self.host.open_popup_in(Some(self.window_id), popup) {
                        Ok(connection) => {
                            self.attach_tab(connection, disposition, false, window, cx)
                        }
                        Err(error) => eprintln!("Could not open auxiliary tab: {error:#}"),
                    }
                }
            }
            // W20: a renderer process asked for a new tab. Only the address is
            // known, so the new tab starts a fresh page (no window.opener).
            BrowserEvent::RemotePopup { url, background } => {
                let previous = self.active;
                self.add_tab(Some(url), window, cx);
                if background {
                    self.select_tab(previous, window, cx);
                }
            }
            // W20: a popup that lives in its opener's renderer process.
            BrowserEvent::RemotePopupTab { popup, background } => match self.host.open_remote_popup(popup) {
                Ok(connection) => {
                    let disposition = if background {
                        RendererPopupDisposition::Background
                    } else {
                        RendererPopupDisposition::Foreground
                    };
                    self.attach_tab(connection, disposition, false, window, cx);
                }
                Err(error) => eprintln!("Could not open popup tab: {error:#}"),
            },
            // W20: a cross-site popup with `window.opener`: its own process, the
            // opener reached through stand-in windows (host.rs, remote_window.rs).
            BrowserEvent::RemoteOpenerPopup { url, link } => {
                match self.host.open_remote_opener_popup(url, link) {
                    Ok(connection) => {
                        self.attach_tab(connection, RendererPopupDisposition::Foreground, false, window, cx);
                    }
                    Err(error) => eprintln!("Could not open popup tab: {error:#}"),
                }
            }
            BrowserEvent::CloseRemoteTab(key) => {
                if let Some(id) = self.remote_tab(key) {
                    self.close_tab(id, window, cx);
                }
            }
            BrowserEvent::ActivateRemoteTab(key) => {
                if let Some(id) = self.remote_tab(key) {
                    self.select_tab(id, window, cx);
                }
            }
            BrowserEvent::Fullscreen { remote_key, request, enter } => {
                let asked = remote_key
                    .and_then(|key| self.remote_tab(key))
                    .or_else(|| self.current().map(|tab| tab.id));
                if enter {
                    self.enter_page_fullscreen(asked, request, window, cx);
                } else if self.page_fullscreen.is_some() {
                    self.leave_page_fullscreen(false, window, cx);
                }
            }
            BrowserEvent::PrintRequested { remote_key, document } => {
                // `window.print()`: the dialog opens for the tab whose page asked.
                let asked = remote_key.and_then(|key| self.remote_tab(key)).or_else(|| {
                    document.and_then(|document| {
                        self.tabs
                            .iter()
                            .find(|tab| tab.state.document.as_ref() == Some(&document))
                            .map(|tab| tab.id)
                    })
                });
                if let Some(id) = asked.or_else(|| self.current().map(|tab| tab.id)) {
                    self.open_print_dialog_for(id, cx);
                }
            }
            BrowserEvent::ClosePopup(popup) => {
                if let Some(tab) = self.tabs.iter().find(|tab| {
                    tab.connection
                        .as_ref()
                        .and_then(|connection| connection.window_identity.auxiliary_window())
                        == Some(&popup)
                }) {
                    self.close_tab(tab.id, window, cx);
                }
            }
        }
    }

    fn attach_tab(
        &mut self,
        connection: TabConnection,
        disposition: RendererPopupDisposition,
        show_new_tab_page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_id;
        self.next_id += 1;
        let mut state = connection.state.clone();
        let mut frames = connection.viewport.subscribe();
        cx.spawn_in(window, async move |view, cx| {
            loop {
                let update = state.borrow_and_update().clone();
                if cx
                    .update(|window, cx| {
                        view.update(cx, |browser, cx| {
                            browser.receive_state(id, update, window, cx)
                        })
                    })
                    .is_err()
                {
                    break;
                }
                if state.changed().await.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |view, cx| {
            while frames.changed().await.is_ok() {
                let _ = frames.borrow_and_update();
                if cx
                    .update(|window, cx| {
                        view.update(cx, |browser, cx| {
                            if let Some(shown) = browser.surface_for(id) {
                                shown.update(cx, |surface, cx| {
                                    surface.request_display_tick(window, cx);
                                    cx.notify();
                                });
                            }
                        })
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        // The new page gets the saved permission decisions and the color scheme.
        self.permission_revision = u64::MAX;
        let _ = connection
            .commands
            .send(TabCommand::ColorScheme(Self::page_color_scheme(window)));
        self.tabs.push(Tab {
            id,
            connection: Some(connection),
            state: TabState::default(),
            zoom: 1.,
            show_new_tab_page,
            page_focus: !show_new_tab_page,
            hidden: false,
        });
        if disposition != RendererPopupDisposition::Background {
            self.select_tab(id, window, cx);
        } else {
            cx.notify();
        }
    }

    /// Page work the AI agent asked for, done on the active tab.
    fn serve_ai_page_op(
        &mut self,
        op: crate::ai_backend::PageOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ai_backend::PageOp;
        match op {
            PageOp::Evaluate { script, reply } => {
                let (answer, result) = tokio::sync::oneshot::channel();
                let sent = self
                    .current()
                    .and_then(|tab| tab.connection.as_ref())
                    .is_some_and(|connection| {
                        connection
                            .commands
                            .send(TabCommand::Evaluate { script, reply: answer })
                            .is_ok()
                    });
                if !sent {
                    let _ = reply.send(Err("no page is open".into()));
                    return;
                }
                cx.background_spawn(async move {
                    let value = result.await.unwrap_or_else(|_| Err("the tab closed".into()));
                    let _ = reply.send(value);
                })
                .detach();
            }
            PageOp::Navigate { url, reply } => {
                self.open_address(&url, window, cx);
                let _ = reply.send(Ok(()));
            }
            PageOp::Mcp(op) => self.serve_mcp_op(op, window, cx),
        }
    }

    /// Requests of the MCP server (`mcp_host.rs`) for any tab of the window.
    fn serve_mcp_op(
        &mut self,
        op: crate::ai_backend::McpOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ai_backend::{McpOp, McpTab};
        // The page tabs only: the downloads tab has no page connection.
        let has_page = |browser: &Self, id: TabId| {
            browser
                .tabs
                .iter()
                .any(|tab| tab.id == id && tab.connection.is_some())
        };
        match op {
            McpOp::Tabs { reply } => {
                let list = self
                    .tabs
                    .iter()
                    .filter(|tab| tab.connection.is_some())
                    .map(|tab| {
                        let (url, title) = match tab.state.navigation.as_ref() {
                            Some(nav) => (nav.url.as_str().to_owned(), nav.title.clone()),
                            None => ("about:blank".to_owned(), String::new()),
                        };
                        McpTab { id: tab.id, url, title, active: tab.id == self.active }
                    })
                    .collect();
                let _ = reply.send(list);
            }
            McpOp::NewTab { url, reply } => {
                let id = self.next_id;
                self.add_tab(url, window, cx);
                let _ = reply.send(has_page(self, id).then_some(id));
            }
            McpOp::CloseTab { tab, reply } => {
                let found = has_page(self, tab);
                if found {
                    self.close_tab(tab, window, cx);
                }
                let _ = reply.send(found);
            }
            McpOp::Activate { tab, reply } => {
                let found = has_page(self, tab);
                if found {
                    self.select_tab(tab, window, cx);
                }
                let _ = reply.send(found);
            }
            McpOp::Navigate { tab, url, reply } => {
                let found = has_page(self, tab);
                if found && tab == self.active {
                    self.open_address(&url, window, cx);
                } else if let Some(connection) = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab)
                    .and_then(|t| t.connection.as_ref())
                {
                    let _ = connection.commands.send(TabCommand::Navigate(Some(url)));
                }
                let _ = reply.send(found);
            }
            McpOp::Reload { tab, reply } => {
                let sent = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab)
                    .and_then(|t| t.connection.as_ref())
                    .is_some_and(|c| c.commands.send(TabCommand::Navigate(None)).is_ok());
                let _ = reply.send(sent);
            }
            McpOp::History { tab, delta, reply } => {
                let sent = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab)
                    .and_then(|t| t.connection.as_ref())
                    .is_some_and(|c| c.commands.send(TabCommand::History(delta)).is_ok());
                let _ = reply.send(sent);
            }
            McpOp::Evaluate { tab, script, reply } => {
                let (answer, result) = tokio::sync::oneshot::channel();
                let sent = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab)
                    .and_then(|t| t.connection.as_ref())
                    .is_some_and(|c| {
                        c.commands
                            .send(TabCommand::Evaluate { script, reply: answer })
                            .is_ok()
                    });
                if !sent {
                    let _ = reply.send(Err("no such tab".into()));
                    return;
                }
                cx.background_spawn(async move {
                    let value = result.await.unwrap_or_else(|_| Err("the tab closed".into()));
                    let _ = reply.send(value);
                })
                .detach();
            }
            McpOp::Capture { tab, full_page, reply } => {
                let sent = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab)
                    .and_then(|t| t.connection.as_ref())
                    .map(|c| {
                        let (answer, result) = tokio::sync::oneshot::channel();
                        c.commands
                            .send(TabCommand::Capture { full_page, reply: answer })
                            .is_ok()
                            .then_some(result)
                    });
                let Some(Some(result)) = sent else {
                    let _ = reply.send(Err("no such tab".into()));
                    return;
                };
                cx.background_spawn(async move {
                    let png = result.await.unwrap_or_else(|_| Err("the tab closed".into()));
                    let _ = reply.send(png);
                })
                .detach();
            }
            McpOp::InspectorAttach { tab, session, sink, reply } => {
                let sent = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab)
                    .and_then(|t| t.connection.as_ref())
                    .map(|c| {
                        let (answer, result) = tokio::sync::oneshot::channel();
                        c.commands
                            .send(TabCommand::Inspector(crate::host_inspector::InspectorCommand::Attach {
                                session,
                                sink,
                                reply: answer,
                            }))
                            .is_ok()
                            .then_some(result)
                    });
                let Some(Some(result)) = sent else {
                    let _ = reply.send(Err("no such tab".into()));
                    return;
                };
                cx.background_spawn(async move {
                    let attached = result.await.unwrap_or_else(|_| Err("the tab closed".into()));
                    let _ = reply.send(attached);
                })
                .detach();
            }
            McpOp::Ask { description, approval } => {
                if !self.ai_open {
                    self.set_ai(true, window, cx);
                }
                self.ai
                    .update(cx, |panel, cx| panel.external_ask(description, approval, cx));
            }
        }
    }

    /// Requests from the built-in Svelte pages (Settings, Notes, onboarding).
    fn receive_page_event(
        &mut self,
        event: crate::internal_pages::PageUiEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::internal_pages::{PageRequest, PageUiEvent};
        match event {
            PageUiEvent::SettingsChanged => {
                self.restyle_start_page();
                self.push_color_scheme(window);
                window.refresh();
                cx.notify();
            }
            PageUiEvent::Request(PageRequest::OpenUrl { url, new_tab }) => {
                if new_tab {
                    self.add_tab(Some(url), window, cx);
                } else {
                    self.open_address(&url, window, cx);
                }
            }
            PageUiEvent::Request(PageRequest::OnboardingFinished) => {
                let home = settings::get().home_url;
                self.open_address(&home, window, cx);
            }
            PageUiEvent::Request(PageRequest::SavePath { id, name }) => {
                let directory = dirs::download_dir()
                    .or_else(dirs::home_dir)
                    .unwrap_or_else(std::env::temp_dir);
                let chosen = cx.prompt_for_new_path(&directory, Some(&name));
                cx.spawn(async move |_, _| {
                    let path = match chosen.await {
                        Ok(Ok(path)) => path,
                        // No dialog could be shown (no desktop portal): keep the
                        // file in Downloads under a free name rather than lose it.
                        _ => {
                            let given = std::path::Path::new(&name);
                            let stem = given.file_stem().and_then(|s| s.to_str()).unwrap_or("aries-export");
                            let extension = given.extension().and_then(|s| s.to_str()).unwrap_or("txt");
                            Some(commands::free_path(stem, extension))
                        }
                    };
                    crate::internal_pages::answer_save_path(id, path);
                })
                .detach();
            }
            PageUiEvent::Request(PageRequest::Command(id)) => {
                let active = self.active;
                match id.as_str() {
                    "tab.new" => self.add_tab(None, window, cx),
                    "tab.close" | "tabs.close" => self.close_tab(active, window, cx),
                    "tab.reopen" => self.reopen(window, cx),
                    "tab.next" | "tab.next.alt" => self.cycle_tabs(1, window, cx),
                    "tab.previous" | "tab.previous.alt" => self.cycle_tabs(-1, window, cx),
                    "browser.downloads" => self.show_downloads(window, cx),
                    "browser.settings" => self.add_tab(Some("aries://settings/".into()), window, cx),
                    "browser.notes" => self.add_tab(Some("aries://notes/".into()), window, cx),
                    "browser.tasks" => self.add_tab(Some("aries://tasks/".into()), window, cx),
                    "browser.work" | "settings.ai" => self.set_ai(true, window, cx),
                    "browser.return" => self.send(TabCommand::History(-1)),
                    other => {
                        if !self.run_command(other, window, cx) {
                            eprintln!("Aries: page command {other} is not wired yet");
                        }
                    }
                }
            }
        }
    }

    fn show_downloads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = if let Some(tab) = self.tabs.iter().find(|tab| tab.connection.is_none()) {
            tab.id
        } else {
            let id = self.next_id;
            self.next_id += 1;
            self.tabs.push(Tab {
                id,
                connection: None,
                state: TabState::default(),
                zoom: 1.,
                show_new_tab_page: false,
                page_focus: true,
                hidden: false,
            });
            id
        };
        self.select_tab(id, window, cx);
        self.popup = None;
        self.focus_page(window, cx);
        cx.notify();
    }

    /// A page asked for fullscreen: hide the window's chrome, fill the
    /// screen, and tell the page it worked.
    fn enter_page_fullscreen(
        &mut self,
        tab: Option<TabId>,
        request: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = tab.filter(|tab| *tab == self.active) else {
            // Only the tab on screen may take the screen.
            self.send_fullscreen_answer(tab, crate::host::FullscreenAnswer::Done { request, ok: false });
            return;
        };
        self.page_fullscreen = Some(tab);
        if !window.is_fullscreen() {
            window.toggle_fullscreen();
            self.fullscreen_by_page = true;
            self.fullscreen_entered_at = Some(std::time::Instant::now());
        }
        self.send_fullscreen_answer(Some(tab), crate::host::FullscreenAnswer::Done { request, ok: true });
        cx.notify();
    }

    /// Ends page fullscreen: restores the chrome and the window. `tell_page`
    /// is false when the page itself asked to leave.
    pub(crate) fn leave_page_fullscreen(
        &mut self,
        tell_page: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.page_fullscreen.take() else {
            return;
        };
        if std::mem::take(&mut self.fullscreen_by_page) && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        if tell_page {
            self.send_fullscreen_answer(Some(tab), crate::host::FullscreenAnswer::Exited);
        }
        cx.notify();
    }

    pub(crate) const fn page_is_fullscreen(&self) -> bool {
        self.page_fullscreen.is_some()
    }

    fn send_fullscreen_answer(&self, tab: Option<TabId>, answer: crate::host::FullscreenAnswer) {
        let commands = tab
            .and_then(|tab| self.tabs.iter().find(|candidate| candidate.id == tab))
            .and_then(|tab| tab.connection.as_ref())
            .map(|connection| connection.commands.clone());
        match commands {
            Some(commands) => {
                let _ = commands.send(TabCommand::Fullscreen(answer));
            }
            // No page to tell: refuse the request so its promise settles.
            None => {
                if let crate::host::FullscreenAnswer::Done { request, .. } = answer {
                    aries_core::fullscreen_channel::complete(request, Err("no tab".to_owned()));
                }
            }
        }
    }

    fn select_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if self.active == id {
            return;
        }
        // Switching tabs ends page fullscreen.
        self.leave_page_fullscreen(true, window, cx);
        // Moving between the two sides of a split keeps the page focused.
        let within_split = self
            .split
            .as_ref()
            .is_some_and(|split| split.contains(self.active) && split.contains(id));
        let page_has_focus = self.active_surface().read(cx).focus.is_focused(window);
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == self.active) {
            tab.page_focus = page_has_focus;
        }
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let tab = &self.tabs[index];
        self.tab_scroll.scroll_to_item(index);
        let page_focus = tab.page_focus;
        self.active = id;
        permission_prompt::set_foreground_tab(id);
        crate::content_blocking::set_focused_page(id, tab.url());
        let title = tab.title();
        self.popup = None;
        if let Some(split) = self.split.as_mut() {
            split.focus_tab(id);
        }
        self.bind_surfaces(window, cx);
        window.set_window_title(&format!("{title} - Aries"));
        self.update_address(true, window, cx);
        self.sync_ai_page(cx);
        if within_split || page_focus {
            self.focus_page(window, cx);
        } else {
            self.focus_address(window, cx);
        }
        cx.notify();
    }

    fn close_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let tab = self.tabs.remove(index);
        let split_partner = self.split_tab_closed(id);
        self.passwords.remove(&id);
        self.media.forget(id);
        self.mini.forget(id);
        permission_prompt::tab_closed(id);
        if let Some(auxiliary) = tab
            .connection
            .as_ref()
            .and_then(|connection| connection.window_identity.auxiliary_window())
        {
            auxiliary.close();
        }
        let url = (!tab.show_new_tab_page).then(|| {
            tab.connection
                .as_ref()
                .and_then(|connection| {
                    connection
                        .state
                        .borrow()
                        .navigation
                        .as_ref()
                        .map(|navigation| navigation.url.to_string())
                })
                .unwrap_or_else(|| tab.url().to_owned())
        });
        if !tab.hidden {
            self.closed.push(url);
        }
        if self.closed.len() > 20 {
            self.closed.remove(0);
        }
        if self.tabs.iter().all(|tab| tab.hidden) {
            self.flush_library();
            window.remove_window();
        } else if id == self.active {
            // The next listed tab, else the last one (never a hidden page).
            let next = split_partner
                .filter(|partner| self.tabs.iter().any(|tab| tab.id == *partner))
                .or_else(|| {
                    self.tabs[index.min(self.tabs.len())..]
                        .iter()
                        .find(|tab| !tab.hidden)
                        .or_else(|| self.tabs.iter().rev().find(|tab| !tab.hidden))
                        .map(|tab| tab.id)
                });
            if let Some(next) = next {
                self.select_tab(next, window, cx);
            }
        } else {
            // A tab that was not in front closed: a split it belonged to is
            // over, so the surfaces follow the active tab again.
            self.bind_surfaces(window, cx);
        }
        cx.notify();
    }

    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(url) = self.closed.pop() {
            self.add_tab(url, window, cx);
        }
    }

    fn move_tab(&mut self, source: TabId, target: TabId, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|tab| tab.id == source) else {
            return;
        };
        let Some(to) = self.tabs.iter().position(|tab| tab.id == target) else {
            return;
        };
        if from != to {
            let tab = self.tabs.remove(from);
            self.tabs.insert(to, tab);
            cx.notify();
        }
    }

    fn cycle_tabs(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let listed: Vec<TabId> = self.tabs.iter().filter(|tab| !tab.hidden).map(|tab| tab.id).collect();
        if listed.is_empty() {
            return;
        }
        let from = listed.iter().position(|id| *id == self.active).unwrap_or(0);
        let next = (from as isize + step).rem_euclid(listed.len() as isize) as usize;
        self.select_tab(listed[next], window, cx);
    }

    fn receive_state(
        &mut self,
        id: TabId,
        state: TabState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = self.surface_for(id);
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let document_changed = tab.state.document != state.document;
        let was_loading = tab.state.loading;
        let is_loading = state.loading;
        if state.navigation != tab.state.navigation
            && let Some(navigation) = state.navigation.as_ref()
        {
            self.address.update(cx, |address, cx| {
                address.remember(&navigation.url, &navigation.title, cx);
            });
            // History and top sites (not in a private window, which keeps none).
            if !self.private {
                let previous = tab.state.navigation.as_ref();
                if previous.is_none_or(|previous| previous.url != navigation.url) {
                    crate::page_commands::storage::record_visit(
                        navigation.url.as_str(),
                        &navigation.title,
                        false,
                    );
                } else if !navigation.title.is_empty() {
                    crate::page_commands::storage::set_page_title(
                        navigation.url.as_str(),
                        &navigation.title,
                    );
                }
            }
        }
        tab.state = state;
        if let Some(shown) = shown.as_ref() {
            if document_changed && let Some(zoom) = site_panel::zoom_for(tab.url()) {
                tab.zoom = zoom;
                shown.update(cx, |surface, cx| surface.set_zoom(zoom, cx));
            }
            let document = tab.state.document;
            let editor = tab.state.editor.clone();
            let ack = tab.state.editor_ack;
            shown.update(cx, |surface, cx| {
                surface.update_editor(document, editor, ack, window, cx)
            });
            if document_changed {
                shown.update(cx, |surface, cx| surface.clear_frame(window, cx));
            }
        }
        if id == self.active {
            crate::content_blocking::set_focused_page(id, tab.url());
            self.update_address(false, window, cx);
            let title = self.current().map_or_else(
                || "Aries".to_owned(),
                |tab| {
                    if self.private {
                        format!("{} - Aries (Private)", tab.title())
                    } else {
                        format!("{} - Aries", tab.title())
                    }
                },
            );
            window.set_window_title(&title);
            self.sync_ai_page(cx);
        }
        self.password_state_changed(id, document_changed, cx);
        if was_loading && !is_loading {
            self.inject_extension_scripts(id);
        }
        if document_changed {
            self.media.forget(id);
            self.mini.forget(id);
        }
        cx.notify();
    }

    fn update_address(&mut self, force: bool, window: &Window, cx: &mut Context<Self>) {
        let url = self.current().map_or("", Tab::url);
        let internal = crate::internal_pages::display(url);
        let url = if url == "about:blank" || crate::start_page::is_start_page(url) {
            ""
        } else {
            internal.as_deref().unwrap_or(url)
        };
        if force
            || (!self.address.read(cx).focus.is_focused(window) && self.displayed_address != url)
        {
            let url = url.to_owned();
            self.displayed_address.clone_from(&url);
            self.address.update(cx, |address, cx| address.show(url, cx));
        }
    }

    fn open_address(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if download_page::is_downloads_url(text) {
            self.show_downloads(window, cx);
            return;
        }
        // ---- W13: rows that are not addresses, aries:// names, PDFs ----
        if is_special(text) && self.run_special_row(text, window, cx) {
            return;
        }
        if let Some(alias) = address_target::internal_alias(text) {
            if alias == "newtab" {
                self.add_tab(None, window, cx);
            } else {
                self.open_address(&alias, window, cx);
            }
            return;
        }
        if let Some(parsed) = address_target(text)
            && let Some(viewer) = address_target::pdf_viewer_url(&parsed)
        {
            self.open_address(&viewer, window, cx);
            return;
        }
        // ---- end W13 ----
        if let Some(url) = address_target(text)
            && let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == self.active)
        {
            let url = url.to_string();
            if tab.connection.is_none() {
                self.add_tab(Some(url), window, cx);
                return;
            }
            tab.show_new_tab_page = false;
            // aries://settings/ and the other built-in pages load from the
            // page server; the address bar keeps the aries:// form.
            let shown = if crate::start_page::is_start_page(&url) {
                String::new()
            } else {
                url.clone()
            };
            let url = crate::internal_pages::resolve(&url);
            self.displayed_address.clone_from(&shown);
            self.address.update(cx, |address, cx| address.show(shown, cx));
            self.send(TabCommand::Navigate(Some(url)));
            self.focus_page(window, cx);
            self.popup = None;
            cx.notify();
        }
    }

    // ---- W13: address bar suggestions beyond history ----

    /// Recomputes the extra suggestion rows for the text in the address bar
    /// and redraws. Called whenever the bar's text changes.
    fn refresh_address_extras(&mut self, cx: &mut Context<Self>) {
        let (value, typing) = {
            let address = self.address.read(cx);
            (address.value().to_owned(), address.is_typing())
        };
        let extras = if typing && !value.trim().is_empty() {
            self.address_extras(&value, cx)
        } else {
            Vec::new()
        };
        self.address.update(cx, |address, _| address.set_extras(extras));
        cx.notify();
    }

    /// `@bookmarks`, `@history`, `@tabs`, `@actions` lists, or an answer
    /// (sum, unit, currency) plus matches from the bookmark store.
    fn address_extras(&self, value: &str, cx: &Context<Self>) -> Vec<AddressSuggestion> {
        use crate::address::{ACTION_PREFIX, ANSWER_PREFIX, FILL_PREFIX, TAB_PREFIX};
        use crate::address_target::{Scope, matches_words, parse_scope, smart_answer};
        let row = |url: String, title: String| AddressSuggestion { url, title };
        let trimmed = value.trim_start();
        if let Some((scope, query)) = parse_scope(trimmed) {
            return match scope {
                Scope::Actions => shell::COMMANDS
                    .iter()
                    .filter(|command| matches_words(command.title, query))
                    .take(8)
                    .map(|command| {
                        let hint = self.shortcut_hint(command.id).map(|h| format!("  ({h})")).unwrap_or_default();
                        row(format!("{ACTION_PREFIX}{}", command.id), format!("{}{hint}", command.title))
                    })
                    .collect(),
                Scope::Tabs => self
                    .tabs
                    .iter()
                    .filter(|tab| matches_words(&format!("{} {}", tab.title(), tab.url()), query))
                    .take(8)
                    .map(|tab| row(format!("{TAB_PREFIX}{}", tab.id), format!("{}  {}", tab.title(), tab.url())))
                    .collect(),
                Scope::History => {
                    let stored = shell::history_matches(query, 8);
                    match stored {
                        Some(found) => found.into_iter().map(|(url, title)| row(url, title)).collect(),
                        None => self
                            .address
                            .read(cx)
                            .history()
                            .filter(|entry| matches_words(&format!("{} {}", entry.title, entry.url), query))
                            .take(8)
                            .map(|entry| row(entry.url.clone(), entry.title.clone()))
                            .collect(),
                    }
                }
                Scope::Bookmarks => match shell::bookmark_matches(query, 8) {
                    Some(found) => found.into_iter().map(|(url, title)| row(url, title)).collect(),
                    None => vec![row(format!("{FILL_PREFIX}{trimmed}"), "Bookmarks are not available yet".to_owned())],
                },
            };
        }
        if trimmed.starts_with('@') {
            // A lone "@" lists the scopes.
            return [
                ("@bookmarks ", "Search bookmarks"),
                ("@history ", "Search history"),
                ("@tabs ", "Search open tabs"),
                ("@actions ", "Search browser commands"),
            ]
            .into_iter()
            .filter(|(scope, _)| scope.starts_with(trimmed.trim_end()) || trimmed.trim_end() == "@")
            .map(|(scope, title)| row(format!("{FILL_PREFIX}{scope}"), format!("{scope}  {title}")))
            .collect();
        }
        let mut rows = Vec::new();
        if let Some(answer) = smart_answer(trimmed) {
            rows.push(row(format!("{ANSWER_PREFIX}{}", answer.value), answer.title));
        }
        if let Some(found) = shell::bookmark_matches(trimmed, 3) {
            rows.extend(found.into_iter().map(|(url, title)| row(url, title)));
        }
        if let Some(found) = shell::history_matches(trimmed, 4) {
            rows.extend(found.into_iter().map(|(url, title)| row(url, title)));
        }
        rows
    }

    fn focus_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = None;
        self.address
            .update(cx, |address, cx| address.select_all(window, cx));
        cx.notify();
    }

    fn focus_page(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current().is_some_and(|tab| tab.connection.is_none()) {
            self.downloads.read(cx).focus.clone().focus(window, cx);
            return;
        }
        self.active_surface()
            .update(cx, |surface, cx| surface.focus_page(window, cx));
    }

    fn reload_or_stop(&self) {
        let Some(tab) = self.current() else { return };
        self.send(if tab.state.loading {
            TabCommand::Stop
        } else {
            TabCommand::Navigate(tab.state.pending_url.clone())
        });
    }

    fn change_zoom(&mut self, step: i32, cx: &mut Context<Self>) {
        const LEVELS: [f64; 11] = [0.5, 0.67, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5];
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == self.active) else {
            return;
        };
        let index = LEVELS
            .iter()
            .position(|zoom| *zoom == tab.zoom)
            .unwrap_or(4);
        tab.zoom = if step == 0 {
            1.
        } else {
            LEVELS[(index as i32 + step).clamp(0, LEVELS.len() as i32 - 1) as usize]
        };
        let zoom = tab.zoom;
        self.active_surface()
            .update(cx, |surface, cx| surface.set_zoom(zoom, cx));
        cx.notify();
    }

    fn toggle_popup(&mut self, popup: Popup, cx: &mut Context<Self>) {
        self.popup = if self.popup.as_ref() == Some(&popup) {
            None
        } else {
            Some(popup)
        };
        cx.notify();
    }

    /// Picks one of the photos shipped with Aries. The photo is shrunk once
    /// on a background thread, then the setting changes.
    fn set_bundled(&mut self, index: u8, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx
            .background_executor()
            .spawn(async move { wallpaper::bundled_ready(index).is_some() });
        cx.spawn_in(window, async move |view, cx| {
            let ready = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |browser, cx| {
                    if ready {
                        browser.apply_appearance(|s| s.wallpaper = Wallpaper::Bundled(index), window, cx);
                    } else {
                        eprintln!("Aries could not find the wallpaper files");
                    }
                })
            });
        })
        .detach();
    }

    /// Opens or closes the AI panel and remembers the choice.
    fn set_ai(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ai_open = open;
        self.save_ai_layout();
        self.sync_ai_page(cx);
        if open {
            self.ai.update(cx, |panel, cx| panel.focus_input(window, cx));
        } else {
            self.focus_page(window, cx);
        }
        cx.notify();
    }

    fn toggle_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_ai(!self.ai_open, window, cx);
    }

    fn save_ai_layout(&mut self) {
        self.ai_width_dirty = false;
        let (open, width) = (self.ai_open, self.ai_width.round() as u32);
        settings::update(|s| {
            s.ai_panel_open = open;
            s.ai_panel_width = width;
        });
    }

    /// Tells the AI panel which page the user is looking at.
    fn sync_ai_page(&self, cx: &mut Context<Self>) {
        let page = self.current().and_then(|tab| {
            tab.connection.as_ref()?;
            let url = tab.url();
            (url != "about:blank" && !start_page::is_start_page(url)).then(|| PageContext {
                url: url.to_owned(),
                title: tab.title(),
            })
        });
        self.ai.update(cx, |panel, cx| panel.set_page(page, cx));
    }

    fn apply_appearance(
        &mut self,
        change: impl FnOnce(&mut Settings),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = settings::get().wallpaper;
        settings::update(change);
        if settings::get().wallpaper == before {
            // Theme or palette only: the window repaints and the open new tab
            // page restyles in place. Nothing reloads.
            self.restyle_start_page();
        } else {
            self.refresh_start_page(window, cx);
        }
        self.push_color_scheme(window);
        window.refresh();
        cx.notify();
    }

    /// Applies the current colours to an open new tab page without a reload.
    fn restyle_start_page(&mut self) {
        let showing = self
            .current()
            .is_some_and(|tab| start_page::is_start_page(tab.url()));
        if !showing {
            return;
        }
        if let Some(connection) = self.current().and_then(|tab| tab.connection.as_ref()) {
            let (reply, _) = tokio::sync::oneshot::channel();
            let _ = connection.commands.send(TabCommand::Evaluate {
                script: start_page::live_theme_script(),
                reply,
            });
        }
    }

    /// Reloads the current tab when it shows the new tab page, so it picks up
    /// a new wallpaper. The page is built off the window thread, because it
    /// embeds the picture.
    fn refresh_start_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let showing = self
            .current()
            .is_some_and(|tab| start_page::is_start_page(tab.url()));
        if !showing {
            return;
        }
        let task = cx
            .background_executor()
            .spawn(async move { start_page::start_page_url() });
        cx.spawn_in(window, async move |view, cx| {
            let url = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |browser, cx| {
                    let still = browser
                        .current()
                        .is_some_and(|tab| start_page::is_start_page(tab.url()));
                    if still && let Some(url) = url {
                        browser.send(TabCommand::Navigate(Some(url)));
                        browser.update_address(true, window, cx);
                    }
                })
            });
        })
        .detach();
    }

    fn set_wallpaper(&mut self, wall: Wallpaper, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_appearance(|s| s.wallpaper = wall, window, cx);
        if let Wallpaper::Auto(source) = wall
            && !settings::auto_wallpaper_path().is_file()
        {
            self.refresh_wallpaper(source, window, cx);
        }
    }

    fn refresh_wallpaper(&mut self, source: AutoSource, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx
            .background_executor()
            .spawn(async move { wallpaper::refresh_auto(source) });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |browser, cx| {
                    if let Err(error) = result {
                        eprintln!("Aries could not update the wallpaper: {error:#}");
                    }
                    browser.refresh_start_page(window, cx);
                    cx.notify();
                })
            });
        })
        .detach();
    }

    fn choose_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose wallpaper".into()),
        });
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |view, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let result = executor
                .spawn(async move { wallpaper::set_custom(&path) })
                .await;
            let _ = cx.update(|window, cx| {
                view.update(cx, |browser, cx| {
                    if let Err(error) = result {
                        eprintln!("Aries could not use that image: {error:#}");
                    }
                    browser.refresh_start_page(window, cx);
                    window.refresh();
                    cx.notify();
                })
            });
        })
        .detach();
    }

}

impl BrowserWindow {
    /// The page shown while a new tab loads its start page (and when the
    /// start page is unavailable): Aries logo, wordmark and a search plate,
    /// in the upstream UI's new tab look.
    fn new_tab_overlay(&self, colors: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let logo = wallpaper::brand_file("brand/aries-128.png");
        div()
            .debug_selector(|| "new-tab-page".into())
            .absolute()
            .inset_0()
            .bg(colors.page)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(18.))
            .child(match logo {
                Some(path) => gpui::img(path).size(px(72.)).into_any_element(),
                None => div().into_any_element(),
            })
            .child(
                div()
                    .text_color(colors.text)
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(40.))
                    .child("Aries"),
            )
            .child(
                div()
                    .id("start-browsing")
                    .mt(px(6.))
                    .w(px(520.))
                    .max_w_full()
                    .h(px(46.))
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(radius::CONTROL_LARGE))
                    .bg(colors.tile)
                    .text_color(colors.muted)
                    .text_size(px(text::BODY))
                    .cursor_pointer()
                    .hover_style(move |style| style.bg(colors.tile_hover))
                    .on_click(cx.listener(|view, _, window, cx| view.focus_address(window, cx)))
                    .child(glyph(Icon::Search, colors.muted))
                    .child("Search or enter an address"),
            )
    }

    /// The page when it failed to load (the upstream UI NavigationError).
    fn error_overlay(&self, error: String, colors: Palette, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .absolute()
            .inset_0()
            .bg(colors.page)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(crate::icons::sized(Icon::Alert, colors.faint, 32.))
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Unable to load this page"),
            )
            .child(
                div()
                    .max_w(px(480.))
                    .px(px(16.))
                    .text_center()
                    .text_size(px(text::BODY))
                    .text_color(colors.muted)
                    .child(error),
            )
            .child(
                div()
                    .id("retry")
                    .mt(px(8.))
                    .h(px(34.))
                    .px(px(16.))
                    .flex()
                    .items_center()
                    .rounded(px(radius::CONTROL))
                    .bg(colors.row_active)
                    .text_size(px(text::BODY))
                    .cursor_pointer()
                    .hover_style(move |style| style.bg(colors.hover))
                    .on_click(cx.listener(|view, _, _, _| view.reload_or_stop()))
                    .child("Try again"),
            )
    }

    /// The draggable edge between the page and the AI panel.
    fn ai_handle(&self, colors: Palette) -> impl IntoElement {
        div()
            .id("ai-resize")
            .w(px(5.))
            .h_full()
            .flex_shrink_0()
            .cursor_col_resize()
            .bg(colors.border)
            .hover_style(move |style| style.bg(colors.border_strong))
            .on_drag(AiResize, |_, _, _, cx| cx.new(|_| AiResize))
    }
}

impl Render for BrowserWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Palette::for_window(window.appearance());
        let unresponsive = self.current().is_some_and(|tab| tab.state.unresponsive);
        // An unresponsive page has its own bar; the error screen is for failed loads.
        let error = self
            .current()
            .and_then(|tab| tab.state.error.clone())
            .filter(|_| !unresponsive);
        let show_new_tab_page = self
            .current()
            .is_some_and(|tab| tab.show_new_tab_page && !tab.state.loading);
        let showing_downloads = self.current().is_some_and(|tab| tab.connection.is_none());
        let surface = div().relative().flex_1().min_w_0().min_h_0().overflow_hidden();
        let surface = if showing_downloads {
            surface.child(self.downloads.clone())
        } else if let Some(split) = self.split_layout(colors, cx).filter(|_| self.split_showing()) {
            surface.child(split)
        } else if let Some(error) = error {
            surface
                .child(self.surface.clone())
                .child(self.error_overlay(error, colors, cx))
        } else if show_new_tab_page {
            surface
                .child(self.surface.clone())
                .child(self.new_tab_overlay(colors, cx))
        } else {
            surface.child(self.surface.clone())
        };
        // A tab dragged from the strip and dropped on the page opens a split.
        let surface = surface
            .drag_over::<DraggedTab>(move |style, _, _, _| style.border_2().border_color(colors.accent))
            .on_drop(cx.listener(|view, dragged: &DraggedTab, window, cx| {
                view.split_drop(dragged.id, window, cx)
            }));
        let surface = surface.children(self.unresponsive_bar(colors, cx));
        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .bg(colors.page)
            .child(surface)
            .when(self.ai_open, |body| {
                body.child(self.ai_handle(colors)).child(
                    div()
                        .w(px(self.ai_width))
                        .h_full()
                        .flex_shrink_0()
                        .bg(colors.toolbar)
                        .child(self.ai.clone()),
                )
            });
        div()
            .id("browser-window")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .text_color(colors.text)
            .text_size(px(text::BODY))
            .bg(colors.frame)
            .on_action(cx.listener(|view, _: &NewTab, window, cx| view.add_tab(None, window, cx)))
            .on_action(
                cx.listener(|view, _: &CloseTab, window, cx| {
                    view.close_tab(view.active, window, cx)
                }),
            )
            .on_action(cx.listener(|view, _: &ReopenTab, window, cx| view.reopen(window, cx)))
            .on_action(
                cx.listener(|view, _: &ShowDownloads, window, cx| view.show_downloads(window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &FocusAddress, window, cx| view.focus_address(window, cx)),
            )
            .on_action(cx.listener(|view, _: &SearchTabs, window, cx| view.open_search(window, cx)))
            .on_action(cx.listener(|view, _: &ToggleAi, window, cx| view.toggle_ai(window, cx)))
            .on_action(cx.listener(|view, _: &Reload, _, _| view.reload_or_stop()))
            .on_action(cx.listener(|view, _: &GoBack, _, _| view.send(TabCommand::History(-1))))
            .on_action(cx.listener(|view, _: &GoForward, _, _| view.send(TabCommand::History(1))))
            .on_action(cx.listener(|view, _: &NextTab, window, cx| view.cycle_tabs(1, window, cx)))
            .on_action(
                cx.listener(|view, _: &PreviousTab, window, cx| view.cycle_tabs(-1, window, cx)),
            )
            .on_action(cx.listener(|view, _: &ZoomIn, _, cx| view.change_zoom(1, cx)))
            .on_action(cx.listener(|view, _: &ZoomOut, _, cx| view.change_zoom(-1, cx)))
            .on_action(cx.listener(|view, _: &ResetZoom, _, cx| view.change_zoom(0, cx)))
            // Dragging the AI panel's edge sets its width from the cursor.
            .on_drag_move(cx.listener(|view, event: &DragMoveEvent<AiResize>, window, cx| {
                let total = window.viewport_size().width;
                let width = f32::from(total - event.event.position.x);
                view.ai_width = width.clamp(300., (f32::from(total) * 0.6).max(300.));
                view.ai_width_dirty = true;
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, _| {
                    if view.ai_width_dirty {
                        view.save_ai_layout();
                    }
                }),
            )
            .when(self.page_fullscreen.is_none(), |root| {
                root.child(self.tab_strip(colors, cx))
                    .child(self.toolbar(colors, window, cx))
                    .children(self.bookmark_bar(colors, cx))
            })
            .child(body)
            .children(self.permission_bubble(colors, cx))
            .children(self.device_chooser_view(colors, cx))
            .children(self.print_dialog_view(colors, cx))
            .children(self.password_view(colors, window, cx))
            .children(self.media_dock_view(colors, cx))
            .children(self.mini_player_view(colors, cx))
            .children(self.address_suggestions(colors, window, cx))
            .children(self.find_bar_view(colors, cx))
            .children(self.popup(colors, cx))
            .children(self.context_menu_view(colors, window, cx))
            .children(self.tab_menu_view(colors, cx))
    }
}

pub fn bind_keys(cx: &mut App) {
    use gpui::{Menu, MenuItem};
    // Shortcuts are not bound here any more: the keymap (page_commands/shell.rs,
    // editable at aries://settings/#shortcuts) is matched by the key
    // interceptor in `BrowserWindow::new` (see browser/commands.rs), so a key
    // the person unbinds really stops working.
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.set_menus(vec![Menu::new("Aries").items([
        MenuItem::action("Downloads", ShowDownloads),
        MenuItem::action("Quit Aries", Quit),
    ])]);
}
#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui::{TestAppContext, VisualTestContext, WindowHandle, size};

    use super::*;

    fn html_url(html: &str) -> String {
        let html: String = url::form_urlencoded::byte_serialize(html.as_bytes()).collect();
        format!("data:text/html,{}", html.replace('+', "%20"))
    }

    fn wait_for_browser(
        browser: &WindowHandle<BrowserWindow>,
        cx: &mut VisualTestContext,
        message: &str,
        condition: impl Fn(&BrowserWindow) -> bool,
    ) -> anyhow::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if browser.update(cx, |browser, _, _| condition(browser))? {
                return Ok(());
            }
            anyhow::ensure!(Instant::now() < deadline, "{message}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn display_callbacks_stop_at_idle_and_follow_demand_across_resize() -> anyhow::Result<()> {
        let (host, events) = BrowserHost::start(None, None)?;
        let mut app = TestAppContext::single();
        let browser = app.open_window(size(px(640.), px(480.)), |window, cx| {
            BrowserWindow::new(
                Rc::new(host),
                events,
                Some(html_url(concat!(
                    "<title>Animated</title><script>",
                    "requestAnimationFrame(function frame() { requestAnimationFrame(frame); });",
                    "</script>",
                ))),
                window,
                cx,
            )
        });
        let mut cx = VisualTestContext::from_window(browser.into(), &app);
        wait_for_browser(&browser, &mut cx, "animation did not load", |browser| {
            browser
                .current()
                .is_some_and(|tab| tab.title() == "Animated")
        })?;
        let (output, mut ticks) = browser.update(&mut cx, |browser, _, _| {
            let tab = browser.current().unwrap().connection.as_ref().unwrap();
            (
                tab.viewport.clone(),
                tab.display_ticks.as_ref().unwrap().subscribe(),
            )
        })?;
        let mut deliver_tick = |cx: &mut VisualTestContext, revision| -> anyhow::Result<()> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                cx.run_until_parked();
                cx.update(|window, cx| window.simulate_next_frame(cx));
                if ticks.borrow_and_update().0 == revision {
                    return Ok(());
                }
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "no display tick for revision {revision}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        cx.update(|window, cx| window.draw(cx).clear(cx));
        wait_for_browser(
            &browser,
            &mut cx,
            "animation did not request a display tick",
            |_| output.display_tick_request().is_some(),
        )?;
        let first = output.display_tick_request().unwrap();
        deliver_tick(&mut cx, first)?;

        cx.simulate_resize(size(px(740.), px(540.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        wait_for_browser(
            &browser,
            &mut cx,
            "resize did not request a new display revision",
            |_| {
                output
                    .display_tick_request()
                    .is_some_and(|revision| revision > first)
            },
        )?;
        deliver_tick(&mut cx, output.display_tick_request().unwrap())?;

        browser.update(&mut cx, |browser, window, cx| {
            browser.open_address(&html_url("<title>Static</title><p>Idle</p>"), window, cx);
        })?;
        wait_for_browser(
            &browser,
            &mut cx,
            "static document did not settle",
            |browser| {
                browser.current().is_some_and(|tab| {
                    tab.title() == "Static"
                        && output.display_tick_request().is_none()
                        && output
                            .read(|frame| Some(frame.document) == tab.state.document)
                            .unwrap_or(false)
                })
            },
        )?;
        for _ in 0..2 {
            cx.update(|window, cx| window.simulate_next_frame(cx));
            assert!(!ticks.has_changed()?);
        }
        Ok(())
    }

    #[test]
    fn blank_popup_content_is_not_covered_by_the_new_tab_page() -> anyhow::Result<()> {
        let (host, events) = BrowserHost::start(None, None)?;
        let mut app = TestAppContext::single();
        let browser = app.open_window(size(px(640.), px(480.)), |window, cx| {
            BrowserWindow::new(Rc::new(host), events, None, window, cx)
        });
        let mut cx = VisualTestContext::from_window(browser.into(), &app);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("new-tab-page").is_some());

        let html = r#"<script>
            const report = window.open("", "report");
            report.document.title = "Invoice";
            report.document.body.innerHTML = "<h1>Invoice</h1>";
        </script>"#;
        let url = html_url(html);
        browser.update(&mut cx, |browser, window, cx| {
            browser.open_address(&url, window, cx);
        })?;

        wait_for_browser(&browser, &mut cx, "invoice popup did not open", |browser| {
            browser.tabs.len() == 2
                && browser
                    .current()
                    .is_some_and(|tab| tab.url() == "about:blank" && tab.title() == "Invoice")
        })?;

        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("new-tab-page").is_none());
        Ok(())
    }

    #[test]
    fn nested_popup_survives_parent_close_before_adoption() -> anyhow::Result<()> {
        let (host, events) = BrowserHost::start(None, None)?;
        let url = html_url(
            r#"<script>
                const parent = window.open("about:blank", "parent");
                const child = parent.eval('window.open("about:blank", "child")');
                child.document.title = "Nested child";
                parent.close();
                document.title = "Parent closed:" + parent.closed;
            </script>"#,
        );
        let mut app = TestAppContext::single();
        let browser = app.open_window(size(px(640.), px(480.)), |window, cx| {
            BrowserWindow::new(Rc::new(host), events, Some(url), window, cx)
        });
        let mut cx = VisualTestContext::from_window(browser.into(), &app);

        wait_for_browser(&browser, &mut cx, "parent never closed", |browser| {
            browser
                .tabs
                .iter()
                .any(|tab| tab.title() == "Parent closed:true")
        })?;
        wait_for_browser(
            &browser,
            &mut cx,
            "nested child popup did not open",
            |browser| {
                browser.tabs.len() == 2
                    && browser
                        .current()
                        .is_some_and(|tab| tab.title() == "Nested child")
            },
        )?;
        let next = html_url("<title>Child navigated</title>");
        let child = browser.update(&mut cx, |browser, window, cx| {
            // Tab IDs are allocated monotonically, including for tabs later closed.
            assert_eq!(browser.next_id, 3, "the closed parent was attached");
            let child = browser.active;
            browser.open_address(&next, window, cx);
            child
        })?;
        wait_for_browser(
            &browser,
            &mut cx,
            "nested child popup did not navigate",
            |browser| {
                browser.current().is_some_and(|tab| {
                    tab.id == child && tab.url() == next && tab.title() == "Child navigated"
                })
            },
        )?;
        Ok(())
    }
}
