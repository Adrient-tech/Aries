//! Find in page: a small bar at the top right of the page, with a match count
//! (`3/12`), next and previous, and every match highlighted.
//!
//! The search runs inside the page, through `TabCommand::Evaluate`: a script
//! wraps each match in a `<mark>` (all matches yellow, the current one
//! orange), scrolls the current one into view and answers `{total, current}`.
//! Closing the bar takes the marks out again. Wrapping text nodes changes the
//! page's DOM while the bar is open; that is the price of highlight-all
//! without an engine-side highlight API.

use gpui::{Context, Window, div, prelude::*, px};
use serde_json::Value;

use super::BrowserWindow;
use crate::{
    host::TabCommand,
    icons::{Icon, glyph},
    palette::{Palette, radius, text},
    ui::{icon_button, menu_panel, pop_in},
};

/// What the bar shows.
#[derive(Default)]
pub(super) struct FindState {
    pub open: bool,
    /// The text last searched for.
    pub query: String,
    pub total: usize,
    pub current: usize,
    /// The page could not be searched (no document, script failed).
    pub failed: bool,
}

/// `Q` is the JSON text of the search string, `STEP` is 0 new search, 1 next,
/// -1 previous, 2 clear.
const FIND_SCRIPT: &str = r#"(function (q, step) {
  var S = window.__ariesFind || (window.__ariesFind = { marks: [], i: -1, q: '' });
  function clear() {
    S.marks.forEach(function (m) {
      var p = m.parentNode;
      if (!p) return;
      while (m.firstChild) p.insertBefore(m.firstChild, m);
      p.removeChild(m);
      p.normalize();
    });
    S.marks = [];
    S.i = -1;
  }
  try {
    if (step === 2 || !q) { clear(); S.q = ''; return { total: 0, current: 0 }; }
    if (step === 0 || S.q !== q) {
      clear();
      S.q = q;
      var needle = q.toLowerCase(), nodes = [], walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, null), n;
      while ((n = walker.nextNode())) {
        var p = n.parentNode;
        if (!p) continue;
        var t = p.nodeName;
        if (t === 'SCRIPT' || t === 'STYLE' || t === 'NOSCRIPT' || t === 'TEXTAREA' || t === 'TITLE') continue;
        if (n.nodeValue.toLowerCase().indexOf(needle) >= 0) nodes.push(n);
      }
      nodes.forEach(function (node) {
        var text = node.nodeValue, low = text.toLowerCase(), pos = 0, idx, frag = document.createDocumentFragment();
        while ((idx = low.indexOf(needle, pos)) >= 0) {
          if (idx > pos) frag.appendChild(document.createTextNode(text.slice(pos, idx)));
          var m = document.createElement('mark');
          m.setAttribute('data-aries-find', '1');
          m.style.background = '#ffe14d';
          m.style.color = '#000';
          m.textContent = text.substr(idx, needle.length);
          frag.appendChild(m);
          S.marks.push(m);
          pos = idx + needle.length;
        }
        if (pos < text.length) frag.appendChild(document.createTextNode(text.slice(pos)));
        node.parentNode.replaceChild(frag, node);
      });
      S.i = -1;
      step = 1;
    }
    var total = S.marks.length;
    if (total) {
      if (S.i >= 0) S.marks[S.i].style.background = '#ffe14d';
      S.i = S.i < 0 ? (step < 0 ? total - 1 : 0) : (S.i + step + total) % total;
      var cur = S.marks[S.i];
      cur.style.background = '#ff9632';
      cur.scrollIntoView({ block: 'center', inline: 'nearest' });
    }
    return { total: total, current: total ? S.i + 1 : 0 };
  } catch (e) {
    return { error: String(e) };
  }
})(Q, STEP)"#;

fn script(query: &str, step: i32) -> String {
    let query = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".into());
    FIND_SCRIPT
        .replace("(Q, STEP)", &format!("({query}, {step})"))
}

impl BrowserWindow {
    /// Ctrl+F: open the bar (or move to its field) and search for what it holds.
    pub(super) fn show_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current().is_none_or(|tab| tab.connection.is_none()) {
            return;
        }
        self.popup = None;
        self.find_state.open = true;
        self.find.update(cx, |input, cx| input.select_all(window, cx));
        let query = self.find.read(cx).value().to_owned();
        if !query.is_empty() {
            self.run_find(&query, 0, window, cx);
        }
        cx.notify();
    }

    /// Esc or the close button: remove the highlights and give the page focus.
    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_state.open {
            return;
        }
        self.find_state.open = false;
        if !self.find_state.query.is_empty() {
            self.evaluate_in_page(script("", 2), window, cx, |_, _, _| {});
        }
        self.find_state.query.clear();
        self.find_state.total = 0;
        self.find_state.current = 0;
        self.focus_page(window, cx);
        cx.notify();
    }

    /// Next (`1`) or previous (`-1`) match; opens the bar when it is closed.
    pub(super) fn find_step(&mut self, step: i32, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_state.open {
            self.show_find(window, cx);
            return;
        }
        let query = self.find.read(cx).value().to_owned();
        self.run_find(&query, step, window, cx);
    }

    /// The field's text changed: search again from the first match.
    pub(super) fn find_text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_state.open {
            return;
        }
        let query = self.find.read(cx).value().to_owned();
        if query != self.find_state.query {
            self.run_find(&query, 0, window, cx);
        }
    }

    fn run_find(&mut self, query: &str, step: i32, window: &mut Window, cx: &mut Context<Self>) {
        self.find_state.query = query.to_owned();
        if query.is_empty() {
            self.find_state.total = 0;
            self.find_state.current = 0;
            self.find_state.failed = false;
            self.evaluate_in_page(script("", 2), window, cx, |_, _, _| {});
            cx.notify();
            return;
        }
        let asked = query.to_owned();
        self.evaluate_in_page(script(query, step), window, cx, move |browser, value, cx| {
            // A newer search replaced this one while it ran.
            if browser.find_state.query != asked {
                return;
            }
            match value {
                Ok(value) if value.get("error").is_none() => {
                    let number = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0) as usize;
                    browser.find_state.total = number("total");
                    browser.find_state.current = number("current");
                    browser.find_state.failed = false;
                }
                _ => {
                    browser.find_state.total = 0;
                    browser.find_state.current = 0;
                    browser.find_state.failed = true;
                }
            }
            cx.notify();
        });
    }

    /// The bar, or nothing while closed.
    pub(super) fn find_bar_view(&self, colors: Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if !self.find_state.open {
            return None;
        }
        let state = &self.find_state;
        let label = if state.query.is_empty() {
            String::new()
        } else if state.failed {
            "Can't search this page".to_owned()
        } else if state.total == 0 {
            "No matches".to_owned()
        } else {
            format!("{}/{}", state.current, state.total)
        };
        let panel = menu_panel("find-bar", colors)
            .top(px(84.))
            .right(px(24.))
            .w(px(380.))
            .flex()
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(32.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(radius::CONTROL))
                    .bg(colors.field)
                    .child(glyph(Icon::Search, colors.muted))
                    .child(div().flex_1().min_w_0().child(self.find.clone())),
            )
            .child(
                div()
                    .min_w(px(64.))
                    .text_size(px(text::LABEL))
                    .text_color(if state.total == 0 && !state.query.is_empty() {
                        colors.muted
                    } else {
                        colors.faint
                    })
                    .child(label),
            )
            .child(
                icon_button("find-previous", Icon::ChevronUp, "Previous match", true, colors)
                    .on_click(cx.listener(|view, _, window, cx| view.find_step(-1, window, cx))),
            )
            .child(
                icon_button("find-next", Icon::ChevronDown, "Next match", true, colors)
                    .on_click(cx.listener(|view, _, window, cx| view.find_step(1, window, cx))),
            )
            .child(
                icon_button("find-close", Icon::Close, "Close", true, colors)
                    .on_click(cx.listener(|view, _, window, cx| view.close_find(window, cx))),
            );
        Some(pop_in(panel, "find-in").into_any_element())
    }
}

/// Runs `script` in the active tab. Kept here so the find bar and the other
/// page scripts in `browser.rs` share one helper.
impl BrowserWindow {
    pub(super) fn evaluate_in_page(
        &mut self,
        script: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Value, String>, &mut Context<Self>) + 'static,
    ) {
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
            done(self, Err("no page is open".into()), cx);
            return;
        }
        cx.spawn_in(window, async move |view, cx| {
            let value = result.await.unwrap_or_else(|_| Err("the tab closed".into()));
            let _ = cx.update(|_, cx| view.update(cx, |browser, cx| done(browser, value, cx)));
        })
        .detach();
    }
}
