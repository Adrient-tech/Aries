//! DevTools for the tabs of an Aries window.
//!
//! The Chrome DevTools frontend (shipped in `browser/aries/resources/devtools`)
//! speaks the Chrome DevTools Protocol over a WebSocket. This crate serves
//! that frontend and answers the protocol for the window's own tabs. The
//! window hands over its tab list through a [`TabDelegate`]: the server never
//! touches the window, it
//! asks the delegate to list tabs and to run a script in one tab.
//!
//! Why not the `aries-protocol-server` crate? Its CDP targets are engine
//! pages created and owned by its own scheduler, separate from the pages the
//! window shows, so there is no way to point it at a window tab. The bridge
//! splits the protocol two ways:
//!
//! - `agent.js` runs in the page and serves DOM, CSS, Network, Console, Page
//!   and storage commands, and the bridge forwards its events.
//! - V8's own inspector serves Debugger, Profiler, HeapProfiler and Runtime
//!   through a *session* the window opens on the tab's page
//!   ([`TabDelegate::inspector_attach`]); the page truly pauses at a
//!   breakpoint while the commands that resume it still get through.
//!
//! The bridge itself answers `Tracing` (it assembles a trace file from the
//! engine's timeline, V8's CPU profile and the page agent's observers),
//! `Emulation`, `Page.captureScreenshot` and the screencast that device mode
//! shows. `.agents/design/H4-devtools.md` has the details.
//!
//! Security: the server binds to 127.0.0.1; the WebSocket accepts only no
//! `Origin` or its own origin, and the `Host` header must name the loopback
//! address.

mod emulation;
mod server;
mod session;
mod tracing;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

/// A tab the window can be inspected through.
#[derive(Debug, Clone)]
pub struct DevToolsTab {
    pub id: u64,
    pub url: String,
    pub title: String,
}

/// Receives the JSON text of every message of an inspector session.
pub type InspectorSink = Arc<dyn Fn(String) + Send + Sync>;

/// What the bridge needs from the window. All methods are called from worker
/// threads and may block.
pub trait TabDelegate: Send + Sync + 'static {
    fn tabs(&self) -> Vec<DevToolsTab>;
    /// Runs `script` in the tab's page and returns its value as JSON. A
    /// script that evaluates to a promise must be awaited.
    fn evaluate(&self, tab: u64, script: &str) -> Result<Value, String>;
    fn navigate(&self, tab: u64, url: &str) -> bool;
    fn reload(&self, tab: u64) -> bool;
    /// Brings the tab to the front (`Page.bringToFront`).
    fn activate(&self, tab: u64) -> bool;
    /// Opens V8 inspector session `session` on the page of `tab`. Everything
    /// the session says (answers, `Debugger.paused`, ...) goes to `sink` as
    /// JSON text, from any thread.
    fn inspector_attach(&self, tab: u64, session: &str, sink: InspectorSink) -> Result<(), String>;
    /// Hands one protocol command (JSON text) to an open session. It must not
    /// wait for the page: a paused page has to receive `Debugger.resume`.
    fn inspector_dispatch(&self, session: &str, message: &str) -> Result<(), String>;
    /// Closes a session.
    fn inspector_detach(&self, tab: u64, session: &str);
    /// A PNG of the page: its viewport, or the whole document with `full_page`.
    fn capture(&self, tab: u64, full_page: bool) -> Result<Vec<u8>, String>;
    /// Applies the emulation state (a JSON object, `{}` for none): device
    /// metrics, touch points and media features of the tab.
    fn emulate(&self, tab: u64, state: &str) -> Result<(), String>;
    /// A `DOMDebugger` request the page answers itself (event listener and
    /// XHR breakpoints, `getEventListeners`), as a JSON object with `op`.
    fn dom_debugger(&self, tab: u64, request: &str) -> Result<Value, String>;
}

/// Where the frontend files are and where to listen.
pub struct Config {
    /// Directory with `inspector.html` (the `browser/aries/resources/devtools` folder).
    pub frontend_dir: PathBuf,
    /// Port on 127.0.0.1; 0 picks a free one.
    pub port: u16,
}

/// A running bridge.
pub struct DevToolsBridge {
    addr: SocketAddr,
}

impl DevToolsBridge {
    /// Starts the server on its own thread.
    pub fn start(config: Config, delegate: Arc<dyn TabDelegate>) -> std::io::Result<Self> {
        let addr = server::spawn(config, delegate)?;
        Ok(Self { addr })
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The address that opens DevTools for `tab`, for a tab or a window.
    /// `panel` is one of `elements`, `console`, `network`, `sources`,
    /// `timeline` (Performance).
    pub fn frontend_url(&self, tab: u64, panel: Option<&str>) -> String {
        let port = self.addr.port();
        let mut url = format!(
            "http://127.0.0.1:{port}/devtools/inspector.html?ws=127.0.0.1:{port}/devtools/page/tab-{tab}"
        );
        if let Some(panel) = panel {
            url.push_str("&panel=");
            url.push_str(panel);
        }
        url
    }
}
