//! DevTools for the tabs of the window (F12, Ctrl+Shift+I, "Inspect").
//!
//! The window registers a [`DevToolsWindow`] with [`install`]; opening
//! DevTools for a tab then starts the `aries-devtools-bridge` server (once)
//! and asks the window to show the Chrome DevTools frontend it serves, docked
//! at the right or bottom of the tab, or in a window of its own. See
//! `.agents/design/devtools.md` for what the protocol bridge supports.

// Aries' lint config prefers parking_lot, which this crate does not depend on.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use aries_devtools_bridge::{Config, DevToolsBridge, DevToolsTab, InspectorSink, TabDelegate};
use serde_json::Value;

/// Where DevTools appears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dock {
    Right,
    Bottom,
    Window,
}

/// What the window provides. The tab methods are those of [`TabDelegate`];
/// `evaluate` must await a promise the script returns.
pub trait DevToolsWindow: Send + Sync + 'static {
    fn tabs(&self) -> Vec<DevToolsTab>;
    fn evaluate(&self, tab: u64, script: &str) -> Result<Value, String>;
    fn navigate(&self, tab: u64, url: &str) -> bool;
    fn reload(&self, tab: u64) -> bool;
    fn activate(&self, tab: u64) -> bool;
    /// Opens V8 inspector session `session` on the page of `tab`; what the
    /// session says goes to `sink`.
    fn inspector_attach(&self, tab: u64, session: &str, sink: InspectorSink) -> Result<(), String>;
    /// One protocol command for an open session. It never waits for the page.
    fn inspector_dispatch(&self, session: &str, message: &str) -> Result<(), String>;
    fn inspector_detach(&self, tab: u64, session: &str);
    /// A PNG of the page (its viewport, or the whole document).
    fn capture(&self, tab: u64, full_page: bool) -> Result<Vec<u8>, String>;
    /// Applies DevTools device emulation (a JSON object, `{}` for none).
    fn emulate(&self, tab: u64, state: &str) -> Result<(), String>;
    /// A `DOMDebugger` request answered by the page's own debugger.
    fn dom_debugger(&self, tab: u64, request: &str) -> Result<Value, String>;
    /// Shows the DevTools frontend at `url` for the inspected tab `tab`.
    /// Called on any thread: the window forwards to its UI thread.
    fn show_frontend(&self, url: &str, tab: u64, dock: Dock);
}

struct Forward(Arc<dyn DevToolsWindow>);

impl TabDelegate for Forward {
    fn tabs(&self) -> Vec<DevToolsTab> {
        self.0.tabs()
    }
    fn evaluate(&self, tab: u64, script: &str) -> Result<Value, String> {
        self.0.evaluate(tab, script)
    }
    fn navigate(&self, tab: u64, url: &str) -> bool {
        self.0.navigate(tab, url)
    }
    fn reload(&self, tab: u64) -> bool {
        self.0.reload(tab)
    }
    fn activate(&self, tab: u64) -> bool {
        self.0.activate(tab)
    }
    fn inspector_attach(&self, tab: u64, session: &str, sink: InspectorSink) -> Result<(), String> {
        self.0.inspector_attach(tab, session, sink)
    }
    fn inspector_dispatch(&self, session: &str, message: &str) -> Result<(), String> {
        self.0.inspector_dispatch(session, message)
    }
    fn inspector_detach(&self, tab: u64, session: &str) {
        self.0.inspector_detach(tab, session);
    }
    fn capture(&self, tab: u64, full_page: bool) -> Result<Vec<u8>, String> {
        self.0.capture(tab, full_page)
    }
    fn emulate(&self, tab: u64, state: &str) -> Result<(), String> {
        self.0.emulate(tab, state)
    }
    fn dom_debugger(&self, tab: u64, request: &str) -> Result<Value, String> {
        self.0.dom_debugger(tab, request)
    }
}

struct State {
    window: Arc<dyn DevToolsWindow>,
    frontend_dir: PathBuf,
    bridge: Option<DevToolsBridge>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

/// Registers the window. `resources` is the app's resources folder (the one
/// that holds `devtools/`).
pub fn install(window: Arc<dyn DevToolsWindow>, resources: PathBuf) {
    let _ = STATE.set(Mutex::new(State {
        window,
        frontend_dir: resources.join("devtools"),
        bridge: None,
    }));
}

/// Opens DevTools for `tab`. `panel` is `elements`, `console`, `network`,
/// `sources` or `timeline`.
pub fn open(tab: u64, panel: Option<&str>, dock: Dock) -> Result<(), String> {
    let state = STATE.get().ok_or("DevTools is not set up")?;
    let mut state = state.lock().map_err(|_| "DevTools state is poisoned".to_owned())?;
    if state.bridge.is_none() {
        if !state.frontend_dir.join("inspector.html").is_file() {
            return Err("the DevTools frontend is missing; run tools/devtools/fetch_devtools.py".to_owned());
        }
        let delegate = Arc::new(Forward(Arc::clone(&state.window)));
        let bridge = DevToolsBridge::start(
            Config {
                frontend_dir: state.frontend_dir.clone(),
                port: 0,
            },
            delegate,
        )
        .map_err(|e| format!("could not start DevTools: {e}"))?;
        state.bridge = Some(bridge);
    }
    let url = state
        .bridge
        .as_ref()
        .map(|bridge| bridge.frontend_url(tab, panel))
        .ok_or("DevTools did not start")?;
    let window = Arc::clone(&state.window);
    drop(state);
    window.show_frontend(&url, tab, dock);
    Ok(())
}

/// "Inspect" in the page menu: remembers the element at the clicked point
/// (page coordinates in CSS pixels) so the Elements panel selects it, then
/// opens DevTools.
pub fn inspect_at(tab: u64, x: f64, y: f64) -> Result<(), String> {
    let window = {
        let state = STATE.get().ok_or("DevTools is not set up")?;
        let state = state.lock().map_err(|_| "DevTools state is poisoned".to_owned())?;
        Arc::clone(&state.window)
    };
    let script = format!("(()=>{{window.__ariesPick=document.elementFromPoint({x},{y});return true;}})()");
    window.evaluate(tab, &script)?;
    open(tab, Some("elements"), Dock::Right)
}
