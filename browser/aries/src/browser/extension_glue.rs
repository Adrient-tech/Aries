//! Connects `crate::extensions` (the extension host) to the window: tab
//! access for the `chrome.tabs` API, content script injection after a page
//! loads, and the file picker of the Extensions page.

// Aries' lint config prefers parking_lot, which this crate does not depend on.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aries_webext::host::{Bridge, TabInfo};
use gpui::{Context, Window};
use serde_json::Value;
use tokio::sync::oneshot;

use super::devtools_glue::{HANDLES, REQUESTS, Request, commands_of, lock};
use super::{BrowserWindow, TabId};
use crate::extensions::{self, ExtensionWindow};
use crate::host::TabCommand;

/// How long an extension call waits for the window.
const WAIT: Duration = Duration::from_secs(5);

struct WindowBridge;

fn open_tab(url: &str, active: bool, hidden: bool) -> Option<u64> {
    let (reply, answer) = std::sync::mpsc::channel();
    lock(&REQUESTS).push(Request::OpenTab { url: url.to_owned(), active, hidden, reply });
    answer.recv_timeout(WAIT).ok().flatten()
}

impl Bridge for WindowBridge {
    fn tabs(&self) -> Vec<TabInfo> {
        lock(&HANDLES)
            .iter()
            .map(|handle| TabInfo {
                id: handle.id,
                url: handle.url.clone(),
                title: handle.title.clone(),
                active: handle.active,
            })
            .collect()
    }

    fn open_tab(&self, url: &str, active: bool) -> Option<u64> {
        open_tab(url, active, false)
    }

    fn navigate_tab(&self, id: u64, url: &str) -> bool {
        commands_of(id).is_some_and(|commands| commands.send(TabCommand::Navigate(Some(url.to_owned()))).is_ok())
    }

    fn close_tab(&self, id: u64) -> bool {
        if commands_of(id).is_none() {
            return false;
        }
        lock(&REQUESTS).push(Request::CloseTab(id));
        true
    }

    fn eval_in_tab(&self, id: u64, script: &str) -> Result<Value, String> {
        let commands = commands_of(id).ok_or("no such tab")?;
        let (reply, answer) = oneshot::channel();
        commands
            .send(TabCommand::Evaluate { script: script.to_owned(), reply })
            .map_err(|_| "the tab is closed".to_owned())?;
        answer.blocking_recv().map_err(|_| "the tab did not answer".to_owned())?
    }
}

impl ExtensionWindow for WindowBridge {
    fn open_hidden_tab(&self, url: &str) -> Option<u64> {
        // Background pages run in a tab that is not in front and not listed.
        open_tab(url, false, true)
    }

    fn choose_file(&self, folder: bool) -> Option<PathBuf> {
        let mut command = std::process::Command::new("zenity");
        command.arg("--file-selection");
        if folder {
            command.arg("--directory");
        }
        let output = command.output().ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    fn tab_number(&self, key: &str) -> Option<u64> {
        key.trim().parse().ok()
    }

    fn tab_key(&self, number: u64) -> Option<String> {
        lock(&HANDLES).iter().any(|handle| handle.id == number).then(|| number.to_string())
    }
}

/// Registers the window side of extensions. Call once the first window can
/// open tabs.
pub fn install() {
    extensions::set_window(Arc::new(WindowBridge));
}

impl BrowserWindow {
    /// Opens a tab for an extension and returns its number.
    pub(super) fn open_tab_for_extension(
        &mut self,
        url: &str,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TabId> {
        let connection = match self.host.open_tab_in(Some(self.window_id)) {
            Ok(connection) => connection,
            Err(error) => {
                eprintln!("Could not open tab: {error}");
                return None;
            }
        };
        let id = self.next_id;
        let commands = connection.commands.clone();
        let disposition = if active {
            aries_core::page::RendererPopupDisposition::Foreground
        } else {
            aries_core::page::RendererPopupDisposition::Background
        };
        self.attach_tab(connection, disposition, false, window, cx);
        let _ = commands.send(TabCommand::Navigate(Some(url.to_owned())));
        Some(id)
    }

    /// After a page finished loading: runs the content scripts of the
    /// installed extensions that match its address.
    pub(super) fn inject_extension_scripts(&self, id: TabId) {
        let Some(manager) = extensions::manager() else { return };
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else { return };
        let Some(connection) = tab.connection.as_ref() else { return };
        let url = tab.url().to_owned();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        for (_, source) in manager.scripts_for(id, &url) {
            let (reply, _answer) = oneshot::channel();
            let _ = connection.commands.send(TabCommand::Evaluate { script: source, reply });
        }
    }
}
