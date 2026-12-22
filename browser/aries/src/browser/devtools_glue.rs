//! Connects `crate::devtools` (the DevTools bridge server) to the window.
//!
//! The bridge calls from its own threads, so the window publishes a list of
//! its tabs (id, address, title and command channel) here every tick, and the
//! bridge's requests that need the window (activate a tab, show the front end)
//! wait in a queue the window drains on its next tick.

// Aries' lint config prefers parking_lot, which this crate does not depend on.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use aries_devtools_bridge::{DevToolsTab, InspectorSink};
use gpui::{Context, Window};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::BrowserWindow;
use crate::devtools::{self, DevToolsWindow, Dock};
use crate::host::TabCommand;

/// A tab as other threads (DevTools bridge, extension host) see it.
pub(super) struct Handle {
    pub(super) id: u64,
    pub(super) url: String,
    pub(super) title: String,
    pub(super) active: bool,
    pub(super) commands: mpsc::UnboundedSender<TabCommand>,
}

/// Work other threads leave for the window.
pub(super) enum Request {
    Activate(u64),
    Show { url: String },
    /// An extension asks for a tab; the answer is the new tab's number.
    OpenTab { url: String, active: bool, hidden: bool, reply: std::sync::mpsc::Sender<Option<u64>> },
    CloseTab(u64),
}

pub(super) static HANDLES: Mutex<Vec<Handle>> = Mutex::new(Vec::new());
pub(super) static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());

pub(super) fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn commands_of(tab: u64) -> Option<mpsc::UnboundedSender<TabCommand>> {
    lock(&HANDLES).iter().find(|handle| handle.id == tab).map(|handle| handle.commands.clone())
}

struct WindowBridge;

impl DevToolsWindow for WindowBridge {
    fn tabs(&self) -> Vec<DevToolsTab> {
        lock(&HANDLES)
            .iter()
            .map(|handle| DevToolsTab { id: handle.id, url: handle.url.clone(), title: handle.title.clone() })
            .collect()
    }

    fn evaluate(&self, tab: u64, script: &str) -> Result<Value, String> {
        let commands = commands_of(tab).ok_or("no such tab")?;
        let (reply, answer) = oneshot::channel();
        commands
            .send(TabCommand::Evaluate { script: script.to_owned(), reply })
            .map_err(|_| "the tab is closed".to_owned())?;
        answer.blocking_recv().map_err(|_| "the tab did not answer".to_owned())?
    }

    fn navigate(&self, tab: u64, url: &str) -> bool {
        commands_of(tab).is_some_and(|commands| commands.send(TabCommand::Navigate(Some(url.to_owned()))).is_ok())
    }

    fn reload(&self, tab: u64) -> bool {
        let url = lock(&HANDLES).iter().find(|handle| handle.id == tab).map(|handle| handle.url.clone());
        match (commands_of(tab), url) {
            (Some(commands), Some(url)) => commands.send(TabCommand::Navigate(Some(url))).is_ok(),
            _ => false,
        }
    }

    fn activate(&self, tab: u64) -> bool {
        lock(&REQUESTS).push(Request::Activate(tab));
        true
    }

    fn inspector_attach(&self, tab: u64, session: &str, sink: InspectorSink) -> Result<(), String> {
        use crate::host_inspector::InspectorCommand;
        let commands = commands_of(tab).ok_or("no such tab")?;
        let (reply, answer) = oneshot::channel();
        commands
            .send(TabCommand::Inspector(InspectorCommand::Attach { session: session.to_owned(), sink, reply }))
            .map_err(|_| "the tab is closed".to_owned())?;
        answer.blocking_recv().map_err(|_| "the tab did not answer".to_owned())?
    }

    fn inspector_dispatch(&self, session: &str, message: &str) -> Result<(), String> {
        crate::host_inspector::dispatch(session, message.to_owned())
    }

    fn inspector_detach(&self, tab: u64, session: &str) {
        use crate::host_inspector::InspectorCommand;
        if let Some(commands) = commands_of(tab) {
            let _ = commands.send(TabCommand::Inspector(InspectorCommand::Detach { session: session.to_owned() }));
        }
    }

    fn capture(&self, tab: u64, full_page: bool) -> Result<Vec<u8>, String> {
        let commands = commands_of(tab).ok_or("no such tab")?;
        let (reply, answer) = oneshot::channel();
        commands
            .send(TabCommand::Capture { full_page, reply })
            .map_err(|_| "the tab is closed".to_owned())?;
        answer.blocking_recv().map_err(|_| "the tab did not answer".to_owned())?
    }

    fn emulate(&self, tab: u64, state: &str) -> Result<(), String> {
        let commands = commands_of(tab).ok_or("no such tab")?;
        let (reply, answer) = oneshot::channel();
        commands
            .send(TabCommand::Emulation { json: state.to_owned(), reply })
            .map_err(|_| "the tab is closed".to_owned())?;
        answer.blocking_recv().map_err(|_| "the tab did not answer".to_owned())?
    }

    fn dom_debugger(&self, tab: u64, request: &str) -> Result<Value, String> {
        let commands = commands_of(tab).ok_or("no such tab")?;
        let (reply, answer) = oneshot::channel();
        commands
            .send(TabCommand::DomDebugger { json: request.to_owned(), reply })
            .map_err(|_| "the tab is closed".to_owned())?;
        answer.blocking_recv().map_err(|_| "the tab did not answer".to_owned())?
    }

    fn show_frontend(&self, url: &str, _tab: u64, _dock: Dock) {
        // The front end opens in a tab of the window; docking beside the page
        // needs a second surface (see `.agents/design/devtools.md`).
        lock(&REQUESTS).push(Request::Show { url: url.to_owned() });
    }
}

/// Lets the ad blocker's element picker run a script in the tab in front.
fn install_script_runner() {
    crate::content_blocking::set_page_script_runner(|script| {
        let commands = lock(&HANDLES)
            .iter()
            .find(|handle| handle.active)
            .map(|handle| handle.commands.clone())
            .ok_or_else(|| "no tab in front".to_owned())?;
        let (reply, answer) = oneshot::channel();
        commands
            .send(TabCommand::Evaluate { script: script.to_owned(), reply })
            .map_err(|_| "the tab is closed".to_owned())?;
        answer.blocking_recv().map_err(|_| "the tab did not answer".to_owned())?
    });
}

/// Registers the window side of DevTools. Call once at startup.
pub fn install() {
    install_script_runner();
    let Some(resources) = crate::wallpaper::resource_dir() else { return };
    devtools::install(Arc::new(WindowBridge), resources);
}

/// How often the window publishes its tabs and drains requests.
const TICK: Duration = Duration::from_millis(250);

impl BrowserWindow {
    /// Opens DevTools for the tab in front.
    pub(super) fn open_devtools(&mut self, panel: Option<&str>) {
        if let Err(error) = devtools::open(self.active, panel, Dock::Right) {
            eprintln!("Aries: developer tools could not open: {error}");
        }
    }

    /// "Inspect" in the page menu: DevTools opens on the Elements panel with
    /// the element under `point` (CSS pixels of the page) selected. The page
    /// is asked on another thread, so a busy page cannot stall the window.
    pub(super) fn inspect_element(&mut self, point: Option<(f64, f64)>) {
        let Some((x, y)) = point else {
            self.open_devtools(Some("elements"));
            return;
        };
        let tab = self.active;
        std::thread::spawn(move || {
            if let Err(error) = devtools::inspect_at(tab, x, y) {
                eprintln!("Aries: could not inspect the element: {error}");
            }
        });
    }

    pub(super) fn publish_devtools_tabs(&self) {
        let list: Vec<Handle> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let connection = tab.connection.as_ref()?;
                Some(Handle {
                    id: tab.id,
                    url: tab.url().to_owned(),
                    title: tab.title(),
                    active: tab.id == self.active,
                    commands: connection.commands.clone(),
                })
            })
            .collect();
        *lock(&HANDLES) = list;
    }

    fn drain_devtools_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let requests: Vec<Request> = std::mem::take(&mut *lock(&REQUESTS));
        for request in requests {
            match request {
                Request::Activate(tab) => self.select_tab(tab, window, cx),
                Request::Show { url } => self.add_tab(Some(url), window, cx),
                Request::OpenTab { url, active, hidden, reply } => {
                    let id = self.open_tab_for_extension(&url, active, window, cx);
                    if hidden && let Some(tab) = id.and_then(|id| self.tabs.iter_mut().find(|tab| tab.id == id)) {
                        tab.hidden = true;
                        cx.notify();
                    }
                    let _ = reply.send(id);
                }
                Request::CloseTab(tab) => self.close_tab(tab, window, cx),
            }
        }
    }

    /// Publishes the tabs and runs the bridge's requests a few times a second.
    /// Call once from `BrowserWindow::new`.
    pub(super) fn start_devtools_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let alive = cx.update(|window, cx| {
                    view.update(cx, |browser, cx| {
                        browser.publish_devtools_tabs();
                        browser.drain_devtools_requests(window, cx);
                    })
                });
                if !matches!(alive, Ok(Ok(()))) {
                    break;
                }
            }
        })
        .detach();
    }
}
