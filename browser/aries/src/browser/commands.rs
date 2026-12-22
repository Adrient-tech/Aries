//! Keyboard shortcuts and browser commands.
//!
//! Every shortcut is a row of `page_commands::shell::COMMANDS` (the same table
//! the keymap editor on `aries://settings/#shortcuts` edits). One app-wide key
//! interceptor (installed in `BrowserWindow::new`) turns a key press into the
//! canonical text `ctrl+shift+t`, looks it up and runs `run_command`. Menus,
//! the command palette, the address bar's `@actions` and pages that ask for a
//! command by id all end in `run_command` too, so a command is written once.

use std::collections::HashMap;

use gpui::{Context, Keystroke, Window};
use serde_json::Value;

use super::BrowserWindow;
use crate::{
    address::{ACTION_PREFIX, ANSWER_PREFIX, TAB_PREFIX},
    host::TabCommand,
    page_commands::shell,
    settings,
};

/// Lookup tables built from the keymap.
#[derive(Default)]
pub(super) struct Shortcuts {
    /// Keymap version these tables were built for.
    pub version: u64,
    /// `ctrl+shift+t` -> command id.
    pub keys: HashMap<String, &'static str>,
    /// command id -> `Ctrl+Shift+T`, for menus and the palette.
    pub labels: HashMap<&'static str, String>,
}

/// A key press as the keymap spells it: modifiers in the order ctrl, alt,
/// shift, meta, then the key in lower case.
fn stroke_text(stroke: &Keystroke) -> String {
    let m = &stroke.modifiers;
    let mut text = String::new();
    let mut shift = m.shift;
    // Ctrl and "+" (shift + "="): the keymap calls that Ctrl+=.
    let key = if stroke.key == "+" {
        shift = false;
        "=".to_owned()
    } else {
        stroke.key.to_lowercase()
    };
    if m.control {
        text.push_str("ctrl+");
    }
    if m.alt {
        text.push_str("alt+");
    }
    if shift {
        text.push_str("shift+");
    }
    if m.platform {
        text.push_str("meta+");
    }
    text.push_str(&key);
    text
}

/// Keeps file names to letters, digits and a few signs.
pub(super) fn file_stem(title: &str) -> String {
    let stem: String = title
        .chars()
        .map(|ch| if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.') { ch } else { '_' })
        .collect();
    let stem = stem.trim().trim_matches('.').chars().take(60).collect::<String>();
    if stem.is_empty() { "page".to_owned() } else { stem }
}

/// A path in the Downloads folder that does not exist yet.
pub(super) fn free_path(stem: &str, extension: &str) -> std::path::PathBuf {
    let dir = dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir);
    let mut path = dir.join(format!("{stem}.{extension}"));
    let mut number = 1;
    while path.exists() {
        path = dir.join(format!("{stem} ({number}).{extension}"));
        number += 1;
    }
    path
}

/// Builds a complete-page MHTML file inside the page: the document plus the
/// images, style sheets and scripts it links (up to 60 files, 15 MB). Answers
/// the file text, or throws when the page's scripts cannot fetch.
const MHTML_SCRIPT: &str = r#"(function () {
  var MAX = 15 * 1024 * 1024, total = 0, seen = {}, urls = [], parts = [];
  function b64(buf) {
    var b = new Uint8Array(buf), s = '', i;
    for (i = 0; i < b.length; i += 8192) s += String.fromCharCode.apply(null, b.subarray(i, i + 8192));
    return btoa(s);
  }
  function lines(s) { return s.replace(/(.{76})/g, '$1\r\n'); }
  function utf8(s) { return btoa(unescape(encodeURIComponent(s))); }
  function add(u) {
    try { u = new URL(u, document.baseURI).href; } catch (e) { return; }
    if (/^https?:/.test(u) && !seen[u] && urls.length < 60) { seen[u] = 1; urls.push(u); }
  }
  Array.prototype.forEach.call(
    document.querySelectorAll('img[src],link[rel~=stylesheet][href],source[src],script[src]'),
    function (e) { add(e.getAttribute('src') || e.getAttribute('href')); });
  return Promise.all(urls.map(function (u) {
    return fetch(u, { credentials: 'include' }).then(function (r) {
      if (!r.ok) throw 0;
      var type = r.headers.get('content-type') || 'application/octet-stream';
      return r.arrayBuffer().then(function (buf) {
        total += buf.byteLength;
        if (total > MAX) throw 0;
        parts.push('Content-Type: ' + type + '\r\nContent-Transfer-Encoding: base64\r\nContent-Location: ' + u + '\r\n\r\n' + lines(b64(buf)));
      });
    }).catch(function () {});
  })).then(function () {
    var html = '<!DOCTYPE html>\n' + document.documentElement.outerHTML;
    var B = '----=_AriesPart_' + Date.now();
    var main = 'Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\nContent-Location: ' + location.href + '\r\n\r\n' + lines(utf8(html));
    var head = 'From: <Saved by Aries>\r\nSubject: =?utf-8?B?' + utf8(document.title || location.href) + '?=\r\nDate: ' + new Date().toUTCString() + '\r\nMIME-Version: 1.0\r\nContent-Type: multipart/related; type="text/html"; boundary="' + B + '"\r\n\r\n';
    return head + [main].concat(parts).map(function (s) { return '--' + B + '\r\n' + s + '\r\n'; }).join('') + '--' + B + '--\r\n';
  });
})()"#;

impl BrowserWindow {
    // ---- shortcut tables ----

    /// Rebuilds the lookup tables when the keymap changed.
    pub(super) fn sync_shortcuts(&mut self) {
        let version = shell::keymap_version();
        if self.shortcuts.version == version {
            return;
        }
        let (keys, labels) = shell::shortcut_table();
        self.shortcuts = Shortcuts { version, keys, labels };
    }

    /// The shortcut text of a command (`Ctrl+T`), for menus.
    pub(super) fn shortcut_hint(&self, id: &str) -> Option<String> {
        self.shortcuts.labels.get(id).cloned()
    }

    /// Called for every key press in the app before it reaches a widget.
    /// Returns true when the key was a shortcut and was handled.
    pub(super) fn handle_keystroke(
        &mut self,
        stroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A settings page is recording a new shortcut: it needs the raw keys.
        if !window.is_window_active() || shell::is_recording() {
            return false;
        }
        self.sync_shortcuts();
        let Some(&id) = self.shortcuts.keys.get(&stroke_text(stroke)) else {
            return false;
        };
        let address_focused = self.address.read(cx).focus.is_focused(window);
        match id {
            // Esc closes the innermost thing that is open, then stops loading.
            "nav.stop" => {
                // Esc first leaves page fullscreen (`requestFullscreen`).
                if self.page_is_fullscreen() {
                    self.leave_page_fullscreen(true, window, cx);
                    return true;
                }
                if self.find_state.open {
                    self.close_find(window, cx);
                    return true;
                }
                if self.popup.is_some() || self.context_menu.is_some() || self.tab_menu.is_some() {
                    self.popup = None;
                    self.context_menu = None;
                    self.tab_menu = None;
                    self.focus_page(window, cx);
                    cx.notify();
                    return true;
                }
                // The address bar handles its own Esc (restore the address).
                if address_focused || !self.current().is_some_and(|tab| tab.state.loading) {
                    return false;
                }
            }
            // Ctrl+Enter only completes what is typed in the address bar.
            "url.complete" if !address_focused => return false,
            _ => {}
        }
        self.run_command(id, window, cx)
    }

    /// Runs the commands pages asked for (see `shell::queue_command`).
    pub(super) fn run_queued_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for id in shell::take_queued() {
            if !self.run_command(&id, window, cx) {
                eprintln!("Aries: command {id} is not wired yet");
            }
        }
    }

    // ---- commands ----

    /// Runs the browser command `id`. Ids are the upstream UI's keymap ids (see
    /// `shell::COMMANDS`). Returns false for an id this window does not know.
    pub(super) fn run_command(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let active = self.active;
        if let Some(number) = id.strip_prefix("tab.select.") {
            let mut listed = self.tabs.iter().filter(|tab| !tab.hidden);
            let target = match number {
                "last" => listed.last().map(|tab| tab.id),
                digits => digits
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| listed.nth(n.saturating_sub(1)))
                    .map(|tab| tab.id),
            };
            if let Some(target) = target {
                self.select_tab(target, window, cx);
            }
            return true;
        }
        match id {
            // Tabs and windows
            "tab.new" => self.add_tab(None, window, cx),
            "tab.close" | "tabs.close" => self.close_tab(active, window, cx),
            "tab.reopen" => self.reopen(window, cx),
            "tab.next" | "tab.next.alt" => self.cycle_tabs(1, window, cx),
            "tab.previous" | "tab.previous.alt" => self.cycle_tabs(-1, window, cx),
            "tab.search" => self.open_search(window, cx),
            "tab.split" => self.split_toggle(window, cx),
            "tab.split.swap" => self.split_swap(cx),
            "tab.split.close" => self.split_close(window, cx),
            "tab.mute" => self.toggle_mute(window, cx),
            "window.new" => {
                if let Err(error) = shell::open_new_window(None) {
                    eprintln!("Aries: could not open a window: {error}");
                }
            }
            "window.private" => {
                if let Err(error) = shell::open_private_window(None) {
                    eprintln!("Aries: could not open a private window: {error}");
                }
            }
            "window.close" => window.remove_window(),
            "window.fullscreen" => {
                if self.page_is_fullscreen() {
                    self.leave_page_fullscreen(true, window, cx);
                } else {
                    window.toggle_fullscreen();
                }
            }
            "app.quit" => cx.quit(),
            // Page
            "page.save" => self.save_page(window, cx),
            "page.print" | "page.pdf" => self.print_page(window, cx),
            "page.source" => self.view_source(window, cx),
            "page.reader" => self.reader_mode(window, cx),
            "page.devtools" | "page.devtools.alt" => self.open_devtools(None),
            "tool.media" | "media.dock" => {
                self.media_dock_open = !self.media_dock_open;
                cx.notify();
            }
            "find.show" => self.show_find(window, cx),
            "find.next" | "find.next.alt" => self.find_step(1, window, cx),
            "find.previous" | "find.previous.alt" => self.find_step(-1, window, cx),
            // Navigation
            "nav.reload" | "nav.reload.alt" | "nav.reload.hard" | "nav.reload.hard.alt" => {
                // The engine has no cache bypass switch yet, so a hard reload
                // is a reload.
                if let Some(tab) = self.current() {
                    self.send(TabCommand::Navigate(tab.state.pending_url.clone()));
                }
            }
            "nav.stop" => self.send(TabCommand::Stop),
            "nav.back" => self.send(TabCommand::History(-1)),
            "nav.forward" => self.send(TabCommand::History(1)),
            "nav.home" => {
                let home = settings::get().home_url;
                self.open_address(&home, window, cx);
            }
            "zoom.in" => self.change_zoom(1, cx),
            "zoom.out" => self.change_zoom(-1, cx),
            "zoom.reset" => self.change_zoom(0, cx),
            // Address bar
            "url.focus" | "url.focus.alt" | "url.focus.f6" => self.focus_address(window, cx),
            "url.search" => {
                self.address.update(cx, |address, cx| address.show(String::new(), cx));
                self.displayed_address.clear();
                self.focus_address(window, cx);
            }
            "url.complete" => {
                let typed = self.address.read(cx).value().trim().to_owned();
                if typed.is_empty() || typed.contains(['.', ' ', '/', ':']) {
                    self.open_address(&typed, window, cx);
                } else {
                    self.open_address(&format!("https://www.{typed}.com"), window, cx);
                }
            }
            // Pages and tools
            "bookmark.add" => self.toggle_star(window, cx),
            "bookmark.bar" | "tool.bookmarks" | "browser.bookmarks" => {
                self.open_internal("aries://bookmarks/", window, cx);
            }
            "browser.library" => self.open_internal("aries://library/", window, cx),
            "browser.time" => self.open_internal("aries://time/", window, cx),
            "session.restore" => self.restore_previous(window, cx),
            "browser.history" | "tool.history" => self.open_internal("aries://history/", window, cx),
            "browser.downloads" | "tool.downloads" => self.show_downloads(window, cx),
            "browser.clear_data" => self.open_internal("aries://settings/#privacy", window, cx),
            "browser.settings" => self.open_internal("aries://settings/", window, cx),
            "settings.shortcuts" => self.open_internal("aries://settings/#shortcuts", window, cx),
            "browser.extensions" => self.open_internal("aries://extensions/", window, cx),
            "browser.passwords" => self.open_internal("aries://passwords/", window, cx),
            "browser.version" => self.open_internal("aries://version/", window, cx),
            "browser.notes" | "tool.notes" => self.open_internal("aries://notes/", window, cx),
            "browser.tasks" | "tool.tasks" => self.open_internal("aries://tasks/", window, cx),
            "tool.ai" | "browser.work" | "settings.ai" => self.toggle_ai(window, cx),
            "command.palette" | "launcher.toggle" => self.open_palette(window, cx),
            _ => return false,
        }
        true
    }

    /// Opens an `aries://` page: switches to a tab already showing it, or
    /// opens a new tab.
    pub(super) fn open_internal(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let base = url.split('#').next().unwrap_or(url);
        let existing = self.tabs.iter().find(|tab| {
            tab.connection.is_some()
                && crate::internal_pages::display(tab.url())
                    .is_some_and(|shown| shown.split('#').next() == Some(base))
        });
        match existing.map(|tab| tab.id) {
            Some(id) if !url.contains('#') => self.select_tab(id, window, cx),
            _ => self.add_tab(Some(url.to_owned()), window, cx),
        }
    }

    /// Runs a suggestion row of the address bar that is not a page address.
    /// Returns true when `row` was one.
    pub(super) fn run_special_row(&mut self, row: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(id) = row.strip_prefix(ACTION_PREFIX) {
            self.popup = None;
            self.update_address(true, window, cx);
            self.focus_page(window, cx);
            self.run_command(id, window, cx);
            return true;
        }
        if let Some(id) = row.strip_prefix(TAB_PREFIX) {
            if let Ok(id) = id.parse::<u64>() {
                self.select_tab(id, window, cx);
                self.update_address(true, window, cx);
                self.focus_page(window, cx);
            }
            return true;
        }
        if let Some(value) = row.strip_prefix(ANSWER_PREFIX) {
            // Choosing an answer puts the number in the bar.
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(value.to_owned()));
            self.address.update(cx, |address, cx| address.show(value.to_owned(), cx));
            self.displayed_address = value.to_owned();
            cx.notify();
            return true;
        }
        false
    }

    // ---- page scripts: mute, source, save, print ----

    /// Mutes or unmutes every `<video>` and `<audio>` of the page. Sound made
    /// by Web Audio is not covered.
    fn toggle_mute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let script = "(function(){var on=!window.__ariesMuted;window.__ariesMuted=on;\
            Array.prototype.forEach.call(document.querySelectorAll('video,audio'),function(e){e.muted=on;});\
            return on;})()";
        self.evaluate_in_page(script.to_owned(), window, cx, |_, value, _| {
            if let Err(error) = value {
                eprintln!("Aries: could not mute the tab: {error}");
            }
        });
    }

    /// Opens the page's source in a new tab, with line numbers. The script
    /// asks the server for the original text and falls back to the live
    /// document.
    fn view_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.current().map(|tab| tab.url().to_owned()).unwrap_or_default();
        let shown = crate::internal_pages::display(&address).unwrap_or(address);
        self.evaluate_in_page(
            super::reader::SOURCE_SCRIPT.to_owned(),
            window,
            cx,
            move |browser, value, cx| {
                let Ok(Value::String(source)) = value else {
                    eprintln!("Aries: this page has no source to show");
                    return;
                };
                let html = super::reader::view_source_html(&shown, &source);
                match super::reader::data_url(&html) {
                    Some(url) => {
                        browser.pending_source = Some(url);
                        cx.notify();
                    }
                    None => eprintln!("Aries: the page source is too large to show"),
                }
            },
        );
    }

    /// Reader mode: the article of the page, rebuilt as a clean page with no
    /// scripts, in a new tab.
    fn reader_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.current().map(|tab| tab.url().to_owned()).unwrap_or_default();
        if !(address.starts_with("http://") || address.starts_with("https://")) {
            return;
        }
        let dark = crate::palette::is_dark(window.appearance());
        self.evaluate_in_page(
            super::reader::EXTRACT_SCRIPT.to_owned(),
            window,
            cx,
            move |browser, value, cx| {
                let article = value
                    .ok()
                    .and_then(|value| super::reader::Article::from_script_value(&value, &address));
                let Some(article) = article else {
                    eprintln!("Aries: this page has no article to show in reader mode");
                    return;
                };
                match super::reader::data_url(&article.to_html(dark)) {
                    Some(url) => {
                        browser.pending_source = Some(url);
                        cx.notify();
                    }
                    None => eprintln!("Aries: the article is too large for reader mode"),
                }
            },
        );
    }

    /// Saves the page to the Downloads folder as one `.mhtml` file (document
    /// and the files it links). Falls back to the page's HTML alone when the
    /// page's scripts cannot gather the files.
    fn save_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.current().map(|tab| tab.title()).unwrap_or_default();
        let stem = file_stem(&title);
        self.evaluate_in_page(MHTML_SCRIPT.to_owned(), window, cx, move |browser, value, cx| {
            if let Ok(Value::String(text)) = value
                && !text.is_empty()
            {
                let path = free_path(&stem, "mhtml");
                match std::fs::write(&path, text) {
                    Ok(()) => crate::crash_report::log(format!("Saved page to {}", path.display())),
                    Err(error) => eprintln!("Aries: could not save the page: {error}"),
                }
                return;
            }
            // The engine did not hand back the assembled file; keep the HTML.
            browser.pending_html_save = Some(stem);
            cx.notify();
        });
    }

    /// Print and Save as PDF: opens the print dialog (`print_preview.rs`) for
    /// the tab in front.
    fn print_page(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.open_print_dialog(cx);
    }

    /// Finishes work that a script answer asked for and that needs the
    /// window (a new tab, a second script). Called from the render loop's
    /// timer so the answer handlers stay free of `Window`.
    pub(super) fn finish_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(url) = self.pending_source.take() {
            self.add_tab(Some(url), window, cx);
        }
        if let Some(stem) = self.pending_html_save.take() {
            let script = "'<!DOCTYPE html>\\n' + document.documentElement.outerHTML";
            self.evaluate_in_page(script.to_owned(), window, cx, move |_, value, _| {
                if let Ok(Value::String(text)) = value {
                    let path = free_path(&stem, "html");
                    match std::fs::write(&path, text) {
                        Ok(()) => crate::crash_report::log(format!("Saved page to {}", path.display())),
                        Err(error) => eprintln!("Aries: could not save the page: {error}"),
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::Modifiers;

    use super::*;

    fn stroke(key: &str, modifiers: Modifiers) -> Keystroke {
        Keystroke { modifiers, key: key.to_owned(), key_char: None }
    }

    #[test]
    fn key_presses_match_the_keymap_spelling() {
        let ctrl_shift = Modifiers { control: true, shift: true, ..Default::default() };
        assert_eq!(stroke_text(&stroke("T", ctrl_shift)), "ctrl+shift+t");
        let ctrl = Modifiers { control: true, ..Default::default() };
        assert_eq!(stroke_text(&stroke("pagedown", ctrl)), "ctrl+pagedown");
        assert_eq!(stroke_text(&stroke("+", ctrl_shift)), "ctrl+=");
        assert_eq!(stroke_text(&stroke("f11", Modifiers::default())), "f11");
        assert_eq!(
            shell::canonical("Ctrl+Shift+PageDown"),
            Some(stroke_text(&stroke("pagedown", ctrl_shift)))
        );
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_stem("a/b:c"), "a_b_c");
        assert_eq!(file_stem("..."), "page");
    }
}
