//! What the MCP server needs from a browser.
//!
//! Two implementations exist:
//!
//! * `CdpHost` (module `cdp`): talks to the pages of `aries-engine serve`
//!   (headless). Used by `aries-engine mcp`.
//! * The window host in `browser/aries/src/mcp_host.rs`: sends the same
//!   requests the AI panel uses (`PageOp`) to the live tabs of the window.
//!
//! Every tool except tab management, screenshots and real key presses is
//! built from [`BrowserHost::evaluate`], so a host only has to run a script
//! in a tab and return its JSON value.

use serde_json::{Value, json};

pub use crate::safety::BoxFuture;

/// One open tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabInfo {
    /// Opaque id, stable while the tab lives.
    pub id: String,
    pub url: String,
    pub title: String,
    /// The tab the person (or the last `tab_switch`) put in front.
    pub active: bool,
}

impl TabInfo {
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "url": self.url, "title": self.title, "active": self.active})
    }
}

/// Keys and modifiers for [`BrowserHost::press_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPress {
    /// DOM `key` value: `Enter`, `Tab`, `Escape`, `ArrowDown`, `a`, ...
    pub key: String,
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

/// What a host can do. All methods may be called from any thread.
pub trait BrowserHost: Send + Sync + 'static {
    /// Short name for `page_info` and logs: `headless` or `window`.
    fn kind(&self) -> &'static str;

    fn tabs(&self) -> BoxFuture<'_, Result<Vec<TabInfo>, String>>;

    /// Opens a tab (on `url` when given, else a blank or start page).
    fn new_tab(&self, url: Option<String>) -> BoxFuture<'_, Result<TabInfo, String>>;

    fn close_tab(&self, tab: String) -> BoxFuture<'_, Result<(), String>>;

    /// Puts the tab in front.
    fn activate(&self, tab: String) -> BoxFuture<'_, Result<(), String>>;

    /// Starts navigation to an http(s) address. Does not wait for the load.
    fn navigate(&self, tab: String, url: String) -> BoxFuture<'_, Result<(), String>>;

    fn reload(&self, tab: String) -> BoxFuture<'_, Result<(), String>>;

    /// Moves in the tab's history: `-1` back, `1` forward.
    fn history_go(&self, tab: String, delta: i32) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.evaluate(tab, format!("(()=>{{history.go({delta});return true;}})()"))
                .await
                .map(|_| ())
        })
    }

    /// Runs `script` (a synchronous expression) in the tab and returns its
    /// JSON value.
    fn evaluate(&self, tab: String, script: String) -> BoxFuture<'_, Result<Value, String>>;

    /// PNG bytes of the page.
    fn screenshot(&self, tab: String, full_page: bool) -> BoxFuture<'_, Result<Vec<u8>, String>>;

    /// Presses a key in the page. `target` is a JSON object that may hold
    /// `ref` or `selector` (the element to focus first) and `approved` (the
    /// risk kinds the person allowed). The default sends DOM events through
    /// [`evaluate`](Self::evaluate); hosts with real input override it.
    fn press_key(
        &self,
        tab: String,
        key: KeyPress,
        target: Value,
    ) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            self.evaluate(tab, crate::scripts::press_key_script(&key, Some(&target))).await
        })
    }

    /// Optional host-level network log (e.g. from CDP `Network.*` events).
    /// Returns `Ok(None)` when the host relies on in-page script hooks instead.
    fn network_events(
        &self,
        _tab: String,
        _url_contains: Option<String>,
        _limit: usize,
        _clear: bool,
    ) -> BoxFuture<'_, Result<Option<Value>, String>> {
        Box::pin(async { Ok(None) })
    }

    /// Reads the response body for a request id returned by [`Self::network_events`].
    fn network_response_body(
        &self,
        _tab: String,
        _request_id: String,
    ) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async { Err("network_get_body requires a CDP host".to_owned()) })
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted host for tests.

    use std::collections::VecDeque;

    use parking_lot::Mutex;

    use super::*;

    /// Records every call and answers `evaluate` from a queue.
    pub struct FakeHost {
        pub tabs: Mutex<Vec<TabInfo>>,
        pub answers: Mutex<VecDeque<Result<Value, String>>>,
        pub scripts: Mutex<Vec<String>>,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeHost {
        pub fn new(url: &str) -> Self {
            Self {
                tabs: Mutex::new(vec![TabInfo {
                    id: "t1".into(),
                    url: url.into(),
                    title: "Test".into(),
                    active: true,
                }]),
                answers: Mutex::new(VecDeque::new()),
                scripts: Mutex::new(Vec::new()),
                calls: Mutex::new(Vec::new()),
            }
        }

        pub fn answer(&self, value: Value) {
            self.answers.lock().push_back(Ok(value));
        }
    }

    impl BrowserHost for FakeHost {
        fn kind(&self) -> &'static str {
            "fake"
        }
        fn tabs(&self) -> BoxFuture<'_, Result<Vec<TabInfo>, String>> {
            Box::pin(async move { Ok(self.tabs.lock().clone()) })
        }
        fn new_tab(&self, url: Option<String>) -> BoxFuture<'_, Result<TabInfo, String>> {
            Box::pin(async move {
                self.calls.lock().push(format!("new_tab {url:?}"));
                let tab = TabInfo {
                    id: format!("t{}", self.tabs.lock().len() + 1),
                    url: url.unwrap_or_else(|| "about:blank".into()),
                    title: String::new(),
                    active: false,
                };
                self.tabs.lock().push(tab.clone());
                Ok(tab)
            })
        }
        fn close_tab(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                self.calls.lock().push(format!("close_tab {tab}"));
                self.tabs.lock().retain(|t| t.id != tab);
                Ok(())
            })
        }
        fn activate(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                self.calls.lock().push(format!("activate {tab}"));
                Ok(())
            })
        }
        fn navigate(&self, tab: String, url: String) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                self.calls.lock().push(format!("navigate {tab} {url}"));
                Ok(())
            })
        }
        fn reload(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async move {
                self.calls.lock().push(format!("reload {tab}"));
                Ok(())
            })
        }
        fn evaluate(&self, _tab: String, script: String) -> BoxFuture<'_, Result<Value, String>> {
            Box::pin(async move {
                self.scripts.lock().push(script);
                self.answers.lock().pop_front().unwrap_or(Ok(Value::Null))
            })
        }
        fn screenshot(&self, tab: String, _full: bool) -> BoxFuture<'_, Result<Vec<u8>, String>> {
            Box::pin(async move {
                self.calls.lock().push(format!("screenshot {tab}"));
                Ok(vec![0x89, b'P', b'N', b'G'])
            })
        }
    }
}
