//! Window-side logic of the library features (W11): pinned tabs, essentials,
//! tab groups, spaces, muting, the star popover, session restore and moving
//! tabs between windows. The drawing is in `tab_strip.rs` and
//! `bookmark_bar.rs`; the state is in `tab_groups.rs`; the commands from the
//! the upstream UI pages arrive as `WindowRequest`s (`page_commands/library.rs`).

use std::{collections::HashMap, sync::Mutex};

use gpui::{AppContext, Context, Window, point, px};

use super::{
    BrowserWindow, Tab, TabId,
    tab_groups::{
        DEFAULT_SPACE, Edit, EditTarget, Essential, GROUP_COLORS, Group, SavedGroup, SavedTab,
        Sheet, Space, Star, dismiss_previous, read_profile, site_of, with_profile,
    },
};
use crate::{
    address::{Address, AddressEvent},
    host::TabCommand,
    page_commands::library::{self, ClosedEntry, SpaceLook, WindowRequest, store},
};

/// Most essentials a profile keeps.
const MAX_ESSENTIALS: usize = 12;

/// The tab being dragged, for drops into another window. The drag payload
/// (`DraggedTab`) only knows the tab id inside its own window.
#[derive(Clone)]
pub(super) struct ForeignDrag {
    pub serial: u64,
    pub id: TabId,
    pub url: Option<String>,
    pub pinned: bool,
}

pub(super) static DRAG: Mutex<Option<ForeignDrag>> = Mutex::new(None);

pub(super) fn set_drag(drag: Option<ForeignDrag>) {
    *DRAG.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = drag;
}

pub(super) fn current_drag() -> Option<ForeignDrag> {
    DRAG.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// The address worth keeping for a tab: a web page or a built-in `aries://`
/// page. `None` for blank and new tab pages and the downloads tab.
pub(super) fn shareable_url(tab: &Tab) -> Option<String> {
    tab.connection.as_ref()?;
    let url = tab.url();
    if url.is_empty() || url == "about:blank" || crate::start_page::is_start_page(url) {
        return None;
    }
    Some(
        crate::internal_pages::global()
            .and_then(|pages| pages.aries_url(url))
            .unwrap_or_else(|| url.to_owned()),
    )
}

fn host_title(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .unwrap_or_else(|| url.to_owned())
}

impl BrowserWindow {
    // ---- requests ----

    /// Starts draining this window's requests (page commands, other windows).
    /// Call once from `BrowserWindow::new`, after the window exists.
    pub(super) fn start_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut requests) = self.org.requests.take() else {
            return;
        };
        cx.spawn_in(window, async move |view, cx| {
            while let Some(request) = requests.recv().await {
                if cx
                    .update(|window, cx| {
                        view.update(cx, |browser, cx| {
                            browser.handle_library_request(request, window, cx)
                        })
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        if read_profile(|profile| profile.restore) && !self.org.previous.is_empty() {
            self.restore_previous(window, cx);
        }
    }

    pub(super) fn handle_library_request(
        &mut self,
        request: WindowRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live: Vec<TabId> = self.tabs.iter().map(|tab| tab.id).collect();
        self.org.prune(&live);
        match request {
            WindowRequest::Activate(id) => self.activate_tab(id, window, cx),
            WindowRequest::Close(id) | WindowRequest::CloseForeign(id) => {
                self.close_tab(id, window, cx)
            }
            WindowRequest::Back(id) => {
                self.activate_tab(id, window, cx);
                self.send(TabCommand::History(-1));
            }
            WindowRequest::Forward(id) => {
                self.activate_tab(id, window, cx);
                self.send(TabCommand::History(1));
            }
            WindowRequest::Reload(id) => {
                self.activate_tab(id, window, cx);
                self.reload_or_stop();
            }
            WindowRequest::Navigate { id, input } => {
                self.activate_tab(id, window, cx);
                self.open_address(&input, window, cx);
            }
            WindowRequest::Open => self.add_tab(None, window, cx),
            WindowRequest::Split { other } => self.split_open(other, true, window, cx),
            WindowRequest::Unsplit => self.split_close(window, cx),
            WindowRequest::SetEssential { id, essential } => {
                let found = self.tabs.iter().find(|tab| tab.id == id).and_then(|tab| {
                    let url = shareable_url(tab)?;
                    let site = site_of(&url)?;
                    Some((site, url, tab.title()))
                });
                if let Some((site, url, title)) = found {
                    if essential {
                        self.keep_essential(site, url, title);
                    } else {
                        self.release_essential(&site);
                    }
                }
                cx.notify();
            }
            WindowRequest::EssentialKeep(site) => {
                let site = site.trim().trim_start_matches("www.").to_ascii_lowercase();
                if !site.is_empty() && !site.contains(['/', ' ']) {
                    self.keep_essential(site.clone(), format!("https://{site}/"), site);
                }
                cx.notify();
            }
            WindowRequest::EssentialRelease(site) => {
                self.release_essential(&site);
                cx.notify();
            }
            WindowRequest::SetMuted { id, muted } => self.set_muted(id, muted, window, cx),
            WindowRequest::TabMenu { id, x, y } => {
                let position = point(px(x.unwrap_or(40.) as f32), px(y.unwrap_or(36.) as f32));
                self.popup = None;
                self.context_menu = None;
                self.org.sheet = Sheet::None;
                self.tab_menu = Some((position, id));
                cx.notify();
            }
            WindowRequest::DropTab { id, .. } => self.detach_tab(id, window, cx),
            WindowRequest::SpaceCreate { name, look } => self.create_space(name, look, window, cx),
            WindowRequest::SpaceUpdate { id, name, look } => {
                with_profile(|profile| {
                    if let Some(space) = profile.spaces.iter_mut().find(|s| s.id == id) {
                        space.name = name;
                        space.hue = look.hue;
                        space.icon = look.icon;
                    }
                });
                cx.notify();
            }
            WindowRequest::SpaceDelete(id) => self.delete_space(id, window, cx),
            WindowRequest::SpaceReorder { id, before } => {
                with_profile(|profile| {
                    let Some(from) = profile.spaces.iter().position(|s| s.id == id) else {
                        return;
                    };
                    let space = profile.spaces.remove(from);
                    let to = before
                        .and_then(|b| profile.spaces.iter().position(|s| s.id == b))
                        .unwrap_or(profile.spaces.len());
                    profile.spaces.insert(to, space);
                });
                cx.notify();
            }
            WindowRequest::SpaceSwitch(id) => self.switch_space(id, window, cx),
            WindowRequest::SpaceStep(step) => {
                let mut order = vec![DEFAULT_SPACE];
                order.extend(read_profile(|p| p.spaces.iter().map(|s| s.id).collect::<Vec<_>>()));
                if let Some(at) = order.iter().position(|id| *id == self.org.space) {
                    let next = (at as i64 + i64::from(step)).rem_euclid(order.len() as i64) as usize;
                    self.switch_space(order[next], window, cx);
                }
            }
            WindowRequest::SpaceMoveTab { tab, space } => self.move_tab_to_space(tab, space, window, cx),
            WindowRequest::SpacesMenu { .. } => {
                self.popup = None;
                self.org.sheet = Sheet::Spaces;
                cx.notify();
            }
            WindowRequest::ReopenClosed(index) => self.reopen_nth(index, window, cx),
            WindowRequest::BookmarksChanged => {
                self.org.bar_loaded.set(false);
                *self.org.starred.borrow_mut() = (String::new(), None);
                cx.notify();
            }
        }
    }

    /// Selects a tab, first switching to its space when it lives in another.
    pub(super) fn activate_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.iter().any(|tab| tab.id == id) {
            return;
        }
        self.org.space = self.org.space_of(id);
        self.select_tab(id, window, cx);
        if self.org.muted.contains(&id) {
            self.apply_mute(true, window, cx);
        }
        cx.notify();
    }

    // ---- pinned, essentials, mute ----

    /// Pinned tabs come first in the strip, grouped tabs sit together.
    pub(super) fn normalize_order(&mut self) {
        let mut first: HashMap<u32, usize> = HashMap::new();
        let mut keys: HashMap<TabId, (u8, usize, usize)> = HashMap::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            let pinned = self.org.is_pinned(tab.id);
            let anchor = match self.org.tab_group.get(&tab.id) {
                Some(group) if !pinned => *first.entry(*group).or_insert(index),
                _ => index,
            };
            keys.insert(tab.id, (u8::from(!pinned), anchor, index));
        }
        self.tabs.sort_by_key(|tab| keys[&tab.id]);
    }

    pub(super) fn set_pinned(&mut self, id: TabId, pin: bool, cx: &mut Context<Self>) {
        if pin {
            self.org.pinned.insert(id);
            self.org.tab_group.remove(&id);
        } else {
            self.org.pinned.remove(&id);
        }
        self.normalize_order();
        cx.notify();
    }

    /// Mutes or unmutes the media elements of a tab. Only the tab in front can
    /// be scripted, so a background tab is muted when it is next selected.
    /// Sound made by Web Audio is not covered.
    pub(super) fn set_muted(&mut self, id: TabId, muted: bool, window: &mut Window, cx: &mut Context<Self>) {
        if muted {
            self.org.muted.insert(id);
        } else {
            self.org.muted.remove(&id);
        }
        if id == self.active {
            self.apply_mute(muted, window, cx);
        }
        cx.notify();
    }

    fn apply_mute(&mut self, muted: bool, window: &mut Window, cx: &mut Context<Self>) {
        let script = format!(
            "(function(){{window.__ariesMuted={muted};\
             Array.prototype.forEach.call(document.querySelectorAll('video,audio'),function(e){{e.muted={muted};}});\
             return {muted};}})()"
        );
        self.evaluate_in_page(script, window, cx, |_, value, _| {
            if let Err(error) = value {
                eprintln!("Aries: could not mute the tab: {error}");
            }
        });
    }

    pub(super) fn keep_essential(&mut self, site: String, url: String, title: String) {
        with_profile(|profile| {
            if profile.essentials.iter().any(|e| e.site == site) || profile.essentials.len() >= MAX_ESSENTIALS {
                return;
            }
            profile.essentials.push(Essential { site, url, title });
        });
    }

    pub(super) fn release_essential(&mut self, site: &str) {
        with_profile(|profile| profile.essentials.retain(|e| e.site != site));
    }

    /// Click on an essential: its open tab in any space, else a new tab.
    pub(super) fn open_essential(&mut self, site: &str, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.tabs.iter().find_map(|tab| {
            let address = shareable_url(tab)?;
            (site_of(&address).as_deref() == Some(site)).then_some(tab.id)
        });
        match open {
            Some(id) => self.activate_tab(id, window, cx),
            None => self.add_tab(Some(url.to_owned()), window, cx),
        }
    }

    // ---- groups ----

    pub(super) fn group_new_for(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.org.next_group;
        self.org.next_group += 1;
        let color = (group as usize % GROUP_COLORS.len()) as u8;
        self.org.groups.push(Group {
            id: group,
            name: String::new(),
            color,
            collapsed: false,
        });
        self.org.pinned.remove(&id);
        self.org.tab_group.insert(id, group);
        self.normalize_order();
        self.start_edit(EditTarget::Group(group), String::new(), window, cx);
    }

    pub(super) fn group_add(&mut self, id: TabId, group: u32, cx: &mut Context<Self>) {
        self.org.pinned.remove(&id);
        self.org.tab_group.insert(id, group);
        self.normalize_order();
        cx.notify();
    }

    pub(super) fn group_remove(&mut self, id: TabId, cx: &mut Context<Self>) {
        self.org.tab_group.remove(&id);
        cx.notify();
    }

    pub(super) fn group_toggle(&mut self, group: u32, cx: &mut Context<Self>) {
        if let Some(group) = self.org.group_mut(group) {
            group.collapsed = !group.collapsed;
        }
        cx.notify();
    }

    pub(super) fn group_ungroup(&mut self, group: u32, cx: &mut Context<Self>) {
        self.org.tab_group.retain(|_, g| *g != group);
        cx.notify();
    }

    pub(super) fn group_close(&mut self, group: u32, window: &mut Window, cx: &mut Context<Self>) {
        let members: Vec<TabId> = self
            .org
            .tab_group
            .iter()
            .filter(|(_, g)| **g == group)
            .map(|(id, _)| *id)
            .collect();
        for id in members {
            self.close_tab(id, window, cx);
        }
    }

    pub(super) fn group_set_color(&mut self, group: u32, color: u8, cx: &mut Context<Self>) {
        if let Some(group) = self.org.group_mut(group) {
            group.color = color % GROUP_COLORS.len() as u8;
        }
        cx.notify();
    }

    // ---- spaces ----

    fn space_exists(id: u32) -> bool {
        id == DEFAULT_SPACE || read_profile(|p| p.spaces.iter().any(|s| s.id == id))
    }

    pub(super) fn switch_space(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        if !Self::space_exists(id) {
            return;
        }
        // Tabs seen for the first time join the space that was active.
        for tab in &self.tabs {
            self.org.space_of(tab.id);
        }
        self.org.space = id;
        self.org.sheet = Sheet::None;
        if self.org.space_of(self.active) != id {
            let first = self
                .tabs
                .iter()
                .find(|tab| self.org.space_of(tab.id) == id)
                .map(|tab| tab.id);
            match first {
                Some(tab) => self.select_tab(tab, window, cx),
                None => self.add_tab(None, window, cx),
            }
        }
        cx.notify();
    }

    fn create_space(&mut self, name: String, look: SpaceLook, window: &mut Window, cx: &mut Context<Self>) {
        let name = if name.trim().is_empty() { "Space".to_owned() } else { name };
        let id = with_profile(|profile| {
            let id = profile.next_space.max(1);
            profile.next_space = id + 1;
            profile.spaces.push(Space {
                id,
                name,
                hue: look.hue,
                icon: look.icon,
            });
            id
        });
        self.switch_space(id, window, cx);
    }

    /// Deleting a space keeps its tabs: they move to the main space.
    fn delete_space(&mut self, id: u32, window: &mut Window, cx: &mut Context<Self>) {
        if id == DEFAULT_SPACE {
            return;
        }
        for space in self.org.tab_space.get_mut().values_mut() {
            if *space == id {
                *space = DEFAULT_SPACE;
            }
        }
        with_profile(|profile| profile.spaces.retain(|s| s.id != id));
        if self.org.space == id {
            self.switch_space(DEFAULT_SPACE, window, cx);
        }
        cx.notify();
    }

    fn move_tab_to_space(&mut self, tab: TabId, space: u32, window: &mut Window, cx: &mut Context<Self>) {
        if !Self::space_exists(space) || !self.tabs.iter().any(|t| t.id == tab) {
            return;
        }
        self.org.tab_space.get_mut().insert(tab, space);
        self.org.tab_group.remove(&tab);
        if tab == self.active && space != self.org.space {
            let other = self
                .tabs
                .iter()
                .find(|t| t.id != tab && self.org.space_of(t.id) == self.org.space)
                .map(|t| t.id);
            match other {
                Some(other) => self.select_tab(other, window, cx),
                None => self.add_tab(None, window, cx),
            }
        }
        cx.notify();
    }

    // ---- naming (groups, spaces) ----

    pub(super) fn start_edit(
        &mut self,
        target: EditTarget,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| Address::with_placeholder("Name", cx));
        input.update(cx, |input, cx| {
            input.show(initial, cx);
            input.select_all(window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |browser, _, event, window, cx| match event {
            AddressEvent::Submit(text) => browser.finish_edit(Some(text.clone()), window, cx),
            AddressEvent::Cancel => browser.finish_edit(None, window, cx),
        });
        self.org.sheet = Sheet::None;
        self.org.edit = Some(Edit {
            target,
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub(super) fn finish_edit(&mut self, text: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.org.edit.take() else {
            return;
        };
        if let Some(text) = text {
            let text: String = text.trim().chars().take(40).collect();
            match edit.target {
                EditTarget::Group(id) => {
                    if let Some(group) = self.org.group_mut(id) {
                        group.name = text;
                    }
                }
                EditTarget::Space(id) => {
                    if !text.is_empty() {
                        with_profile(|profile| {
                            if let Some(space) = profile.spaces.iter_mut().find(|s| s.id == id) {
                                space.name = text;
                            }
                        });
                    }
                }
                EditTarget::NewSpace => {
                    self.create_space(text, SpaceLook::default(), window, cx);
                }
            }
        }
        self.focus_page(window, cx);
        cx.notify();
    }

    // ---- windows ----

    /// Moves a tab to a window of its own, when the app can open one.
    pub(super) fn detach_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 {
            return;
        }
        let Some(url) = self.tabs.iter().find(|tab| tab.id == id).and_then(shareable_url) else {
            return;
        };
        if library::open_new_window(url) {
            self.close_tab(id, window, cx);
            // It moved, it was not closed: keep it out of "recently closed".
            self.closed.pop();
        }
    }

    /// A tab dragged here from another window: open its page here, in front
    /// of `before`, and close it there.
    pub(super) fn adopt_foreign(
        &mut self,
        drag: ForeignDrag,
        before: Option<TabId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        set_drag(None);
        let Some(url) = drag.url else {
            return;
        };
        self.add_tab(Some(url), window, cx);
        let id = self.active;
        if drag.pinned {
            self.org.pinned.insert(id);
        }
        if let Some(before) = before
            && let (Some(from), Some(to)) = (
                self.tabs.iter().position(|tab| tab.id == id),
                self.tabs.iter().position(|tab| tab.id == before),
            )
        {
            let tab = self.tabs.remove(from);
            self.tabs.insert(to, tab);
            if let Some(group) = self.org.tab_group.get(&before).copied()
                && !drag.pinned
            {
                self.org.tab_group.insert(id, group);
            }
        }
        self.normalize_order();
        library::send_to(drag.serial, WindowRequest::CloseForeign(drag.id));
        cx.notify();
    }

    /// Drop of a tab of this window onto another tab of it.
    pub(super) fn drop_on_tab(&mut self, source: TabId, target: TabId, cx: &mut Context<Self>) {
        if source == target {
            return;
        }
        // Pinned tabs stay in the pinned block, others in theirs.
        if self.org.is_pinned(source) != self.org.is_pinned(target) {
            return;
        }
        self.move_tab(source, target, cx);
        match self.org.tab_group.get(&target).copied() {
            Some(group) if !self.org.is_pinned(source) => {
                self.org.tab_group.insert(source, group);
            }
            _ => {
                self.org.tab_group.remove(&source);
            }
        }
        self.normalize_order();
        cx.notify();
    }

    // ---- recently closed and session ----

    /// Reopens the nth most recently closed tab (0 is the newest).
    pub(super) fn reopen_nth(&mut self, nth: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.closed.len().checked_sub(nth + 1) else {
            return;
        };
        let url = self.closed.remove(index);
        self.org.sheet = Sheet::None;
        self.add_tab(url, window, cx);
    }

    /// Recently closed tabs with a page, newest first.
    pub(super) fn closed_entries(&self) -> Vec<ClosedEntry> {
        self.closed
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, url)| {
                let url = url.clone()?;
                Some(ClosedEntry {
                    index: self.closed.len() - 1 - index,
                    title: host_title(&url),
                    url,
                })
            })
            .collect()
    }

    /// The open tabs as the session file keeps them.
    pub(super) fn saved_tabs(&self) -> Vec<SavedTab> {
        self.tabs
            .iter()
            .filter(|tab| !tab.hidden)
            .filter_map(|tab| {
                let url = shareable_url(tab)?;
                let group = self.org.group_of(tab.id).map(|group| SavedGroup {
                    name: group.name.clone(),
                    color: group.color,
                    collapsed: group.collapsed,
                });
                Some(SavedTab {
                    url,
                    title: tab.title(),
                    pinned: self.org.is_pinned(tab.id),
                    group,
                    space: self.org.space_of(tab.id),
                })
            })
            .collect()
    }

    /// Called while drawing: writes the session when it changed and
    /// publishes the closed tabs for the history page.
    pub(super) fn library_tick(&self) {
        library::note_active(self.org.serial);
        self.org.save_if_due(self.saved_tabs());
        library::publish_closed(self.closed_entries());
        self.record_time();
    }

    /// Feeds the Time page: the seconds spent on the site in front. Counted
    /// when the site changes and at most every 30 s; a gap longer than a
    /// minute means nothing was drawn, so only a minute is counted.
    fn record_time(&self) {
        const EVERY: std::time::Duration = std::time::Duration::from_secs(30);
        const LONGEST: i64 = 60_000;
        // A private window leaves no trace of the sites it shows.
        if self.private {
            return;
        }
        let site = self
            .current()
            .filter(|tab| tab.connection.is_some())
            .map(|tab| tab.url())
            .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
            .and_then(site_of);
        let now = std::time::Instant::now();
        let Ok(mut mark) = self.time_mark.try_borrow_mut() else {
            return;
        };
        let changed = mark.as_ref().map(|(site, _)| site) != site.as_ref();
        if let Some((previous, since)) = mark.as_ref()
            && (changed || now.duration_since(*since) >= EVERY)
        {
            let spent = i64::try_from(now.duration_since(*since).as_millis())
                .unwrap_or(LONGEST)
                .min(LONGEST);
            let previous = previous.clone();
            if spent > 0 {
                std::thread::spawn(move || crate::page_commands::work::record_browse_time(&previous, spent));
            }
        }
        if changed {
            if let Some(site) = site.clone() {
                std::thread::spawn(move || crate::page_commands::work::record_site_open(&site));
            }
            *mark = site.map(|site| (site, now));
        } else if let Some((_, since)) = mark.as_mut()
            && now.duration_since(*since) >= EVERY
        {
            *since = now;
        }
    }

    /// Writes the session now. Call when the window closes or the app quits.
    pub(super) fn flush_library(&self) {
        self.org.flush(self.saved_tabs());
    }

    /// Opens again the tabs the previous run left, with pins, groups, spaces.
    pub(super) fn restore_previous(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = std::mem::take(&mut self.org.previous);
        dismiss_previous();
        if saved.is_empty() {
            return;
        }
        // Blank new tab pages that are open now are replaced by the session.
        let blanks: Vec<TabId> = self
            .tabs
            .iter()
            .filter(|tab| tab.show_new_tab_page && shareable_url(tab).is_none())
            .map(|tab| tab.id)
            .collect();
        let mut groups: HashMap<(String, u8, u32), u32> = HashMap::new();
        let mut first = None;
        for tab in saved {
            let space = if Self::space_exists(tab.space) { tab.space } else { DEFAULT_SPACE };
            self.add_tab(Some(tab.url), window, cx);
            let id = self.active;
            first.get_or_insert(id);
            self.org.tab_space.get_mut().insert(id, space);
            if tab.pinned {
                self.org.pinned.insert(id);
            }
            if let Some(group) = tab.group {
                let key = (group.name.clone(), group.color, space);
                let id_of_group = *groups.entry(key).or_insert_with(|| {
                    let id = self.org.next_group;
                    self.org.next_group += 1;
                    self.org.groups.push(Group {
                        id,
                        name: group.name.clone(),
                        color: group.color,
                        collapsed: group.collapsed,
                    });
                    id
                });
                self.org.tab_group.insert(id, id_of_group);
            }
        }
        for id in blanks {
            self.close_tab(id, window, cx);
            self.closed.pop();
        }
        self.normalize_order();
        if let Some(first) = first {
            self.activate_tab(first, window, cx);
        }
        cx.notify();
    }

    pub(super) fn set_restore_on_start(&mut self, on: bool, cx: &mut Context<Self>) {
        with_profile(|profile| profile.restore = on);
        cx.notify();
    }

    // ---- bookmarks: bar and star ----

    /// The bookmark bar's items, loaded on first use and after a change.
    pub(super) fn bar_items(&self) -> Vec<library::Link> {
        if !self.org.bar_loaded.get() {
            *self.org.bar.borrow_mut() = store::list(None).unwrap_or_default();
            self.org.bar_loaded.set(true);
        }
        self.org.bar.borrow().clone()
    }

    /// Whether the page in front is bookmarked (for the star's filled state).
    pub(super) fn star_filled(&self) -> bool {
        let Some(url) = self.current().and_then(shareable_url) else {
            return false;
        };
        let mut cache = self.org.starred.borrow_mut();
        if cache.0 != url {
            let found = store::find_url(&url).map(|link| link.id);
            *cache = (url, found);
        }
        cache.1.is_some()
    }

    /// Click on the star (Ctrl+D): bookmarks the page and opens the popover
    /// to name it; a second click closes the popover.
    pub(super) fn toggle_star(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.org.star.take().is_some() {
            cx.notify();
            return;
        }
        let Some(tab) = self.current() else {
            return;
        };
        let Some(url) = shareable_url(tab) else {
            return;
        };
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        let title = tab.title();
        let (bookmark, shown) = match store::find_url(&url) {
            Some(link) => (link.id, link.title),
            None => match store::add_link(None, &title, &url) {
                Ok(id) => (id, title),
                Err(error) => {
                    eprintln!("Aries: could not bookmark the page: {error}");
                    return;
                }
            },
        };
        let input = cx.new(|cx| Address::with_placeholder("Name", cx));
        input.update(cx, |input, cx| {
            input.show(shown, cx);
            input.select_all(window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |browser, _, event, _, cx| match event {
            AddressEvent::Submit(text) => browser.finish_star(Some(text.clone()), cx),
            AddressEvent::Cancel => browser.finish_star(None, cx),
        });
        self.popup = None;
        self.org.star = Some(Star {
            url,
            bookmark,
            input,
            _subscription: subscription,
        });
        library::send_all(&WindowRequest::BookmarksChanged);
        cx.notify();
    }

    /// Closes the star popover, keeping a new name when one was typed.
    pub(super) fn finish_star(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let Some(star) = self.org.star.take() else {
            return;
        };
        if let Some(name) = name {
            let name = name.trim();
            if !name.is_empty() {
                let _ = store::rename(star.bookmark, name);
            }
        }
        library::send_all(&WindowRequest::BookmarksChanged);
        cx.notify();
    }

    /// "Remove" in the star popover.
    pub(super) fn remove_star(&mut self, cx: &mut Context<Self>) {
        if let Some(star) = self.org.star.take() {
            let _ = store::remove(star.bookmark);
            library::send_all(&WindowRequest::BookmarksChanged);
        }
        cx.notify();
    }

    /// Items inside a bookmark bar folder (for its dropdown).
    pub(super) fn load_folder(&self, folder: i64) {
        *self.org.folder_items.borrow_mut() = store::list(Some(folder)).unwrap_or_default();
    }
}
