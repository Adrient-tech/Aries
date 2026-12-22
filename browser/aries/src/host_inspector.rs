//! DevTools sessions on the V8 inspector of a tab's page.
//!
//! The DevTools bridge (`aries-devtools-bridge`) opens one *session* per
//! DevTools window. A session is a V8 inspector session of the page: its
//! Debugger, Profiler, HeapProfiler and Runtime commands go to V8 itself, and
//! its answers and notifications (`Debugger.paused`, `Debugger.scriptParsed`,
//! heap snapshot chunks, ...) come back as JSON text through the session's
//! [`Sink`].
//!
//! Where it runs. The page of a tab lives either in this process (`run_tab`
//! in `host.rs`) or in a renderer process. In both cases the session is kept
//! by the process that owns the page: a renderer process runs this same code
//! for its tab, and the browser relays the text over the renderer socket
//! (`RendererRequest::Inspector` / `RendererEvent::Inspector`) through the
//! registry below.
//!
//! Why commands do not go through the tab's command loop. When the page
//! pauses at a breakpoint, V8 runs a nested loop inside the page's script
//! turn and the tab loop of `run_tab` may be waiting for that very turn.
//! `Debugger.resume`, stepping and `Runtime.getProperties` must still reach
//! V8, so a session's commands enter V8's IO ingress (the ingress meant for commands that
//! may interrupt a running page) through a task of their own and never wait behind
//! the tab loop. Other tabs are not affected: a renderer process pauses alone.
//!
//! Commands whose method starts with `Aries.` never reach V8. They control
//! the timeline recorder (`Aries.traceStart`, `Aries.traceStop`) of the
//! process the page lives in.

// Aries' lint config prefers parking_lot, which this crate does not depend on.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use aries_core::page::{
    DevToolsSessionKey, Page, PendingRuntimeInspectorCommandDispatch, RendererAgentAttachmentId,
    RendererPageInspectorEndpoint, RendererRuntimeInspectorMessageBatch,
};
use aries_core::protocol_types::RendererDevToolsAgentToken;
use aries_core::RendererRuntimeInspectorResponseSender;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// Receives the JSON text of every message of one session (answers and notifications).
pub type Sink = Arc<dyn Fn(String) + Send + Sync>;

/// What the window asks a tab's page to do about a session.
pub enum InspectorCommand {
    /// Opens session `session`. The reply says whether the page accepted it.
    Attach { session: String, sink: Sink, reply: oneshot::Sender<Result<(), String>> },
    /// Closes session `session`.
    Detach { session: String },
}

// ---- registry: session name -> where its commands go ---------------------------------------

struct Entry {
    /// Who owns the session: the renderer process key of a remote tab, 0 for a page of this process.
    owner: u64,
    sink: Sink,
    send: Arc<dyn Fn(String) -> bool + Send + Sync>,
}

static SESSIONS: Mutex<Option<HashMap<String, Entry>>> = Mutex::new(None);

fn with_sessions<R>(f: impl FnOnce(&mut HashMap<String, Entry>) -> R) -> R {
    let mut guard = SESSIONS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

/// Remembers a session. `send` hands one protocol command to whatever runs the page.
pub fn register(
    session: &str,
    owner: u64,
    sink: Sink,
    send: impl Fn(String) -> bool + Send + Sync + 'static,
) {
    with_sessions(|sessions| {
        sessions.insert(session.to_owned(), Entry { owner, sink, send: Arc::new(send) });
    });
}

/// Forgets a session (the command channel closes with it).
pub fn unregister(session: &str) {
    with_sessions(|sessions| {
        sessions.remove(session);
    });
}

/// Hands one protocol command (JSON text from the frontend) to the session.
pub fn dispatch(session: &str, text: String) -> Result<(), String> {
    let send = with_sessions(|sessions| sessions.get(session).map(|entry| Arc::clone(&entry.send)))
        .ok_or("the DevTools session is closed")?;
    if send(text) { Ok(()) } else { Err("the DevTools session is closed".to_owned()) }
}

/// Owners (renderer process keys) whose page is paused at a breakpoint.
static PAUSED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn note_pause_state(owner: u64, text: &str) {
    let paused = text.starts_with(r#"{"method":"Debugger.paused""#);
    if !paused && !text.starts_with(r#"{"method":"Debugger.resumed""#) {
        return;
    }
    let mut owners = PAUSED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    owners.retain(|known| *known != owner);
    if paused {
        owners.push(owner);
    }
}

/// Whether the page of renderer `owner` is stopped at a breakpoint. Such a page
/// answers no heartbeat: the window must not call it unresponsive.
pub fn is_paused(owner: u64) -> bool {
    PAUSED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains(&owner)
}

/// A message from a renderer process for session `session`. Only the process
/// that owns the session may speak for it.
pub fn deliver_from_renderer(owner: u64, session: &str, text: String) {
    let sink = with_sessions(|sessions| {
        sessions.get(session).filter(|entry| entry.owner == owner).map(|entry| Arc::clone(&entry.sink))
    });
    if let Some(sink) = sink {
        note_pause_state(owner, &text);
        sink(text);
    }
}

/// Session names of one owner (to close them when its process ends).
pub fn sessions_of(owner: u64) -> Vec<String> {
    with_sessions(|sessions| {
        sessions.iter().filter(|(_, entry)| entry.owner == owner).map(|(name, _)| name.clone()).collect()
    })
}

/// Tells every session of `owner` that its page is gone, then forgets them.
pub fn close_owner(owner: u64) {
    PAUSED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|known| *known != owner);
    for session in sessions_of(owner) {
        let sink = with_sessions(|sessions| sessions.remove(&session).map(|entry| entry.sink));
        if let Some(sink) = sink {
            sink(json!({"method": "Inspector.detached", "params": {"reason": "target_closed"}}).to_string());
        }
    }
}

// ---- notifications of V8 sessions of this process ---------------------------------------------

/// The page published inspector messages (the transport loop of the host calls this).
/// Answers to commands are delivered by the command's own task, so they are skipped here.
pub fn deliver_observation(batch: RendererRuntimeInspectorMessageBatch) {
    let DevToolsSessionKey::Attached(name) = &batch.session else { return };
    let Some(sink) = with_sessions(|sessions| sessions.get(name.as_str()).map(|entry| Arc::clone(&entry.sink)))
    else {
        return;
    };
    for message in batch.messages {
        let value = message.into_v8_inspector_message();
        if value.get("id").is_some() && value.get("method").is_none() {
            continue;
        }
        sink(value.to_string());
    }
}

// ---- the sessions of one tab (in the process that owns its page) --------------------------

struct Current {
    endpoint: Option<RendererPageInspectorEndpoint>,
    attachment: Option<RendererAgentAttachmentId>,
}

/// The DevTools sessions of one tab of this process. Owned by `run_tab`.
pub struct TabInspector {
    current: Arc<Mutex<Current>>,
    sessions: Vec<String>,
    agent: Option<RendererDevToolsAgentToken>,
}

impl Default for TabInspector {
    fn default() -> Self {
        Self {
            current: Arc::new(Mutex::new(Current { endpoint: None, attachment: None })),
            sessions: Vec::new(),
            agent: None,
        }
    }
}

impl TabInspector {
    /// Points the sessions at the page's current document.
    fn adopt(&mut self, page: &mut Page) {
        let attachment = page.renderer_agent_attachment_id().unwrap_or_else(|| {
            let id = RendererAgentAttachmentId::allocate();
            page.bind_renderer_agent_attachment(id);
            id
        });
        let mut current = self.current.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        current.endpoint = Some(page.inspector_endpoint());
        current.attachment = Some(attachment);
        self.agent = Some(page.renderer_devtools_agent_token());
    }

    /// Opens a session on the page.
    pub fn attach(&mut self, page: &mut Page, session: String, sink: Sink) -> Result<(), String> {
        if self.sessions.iter().any(|known| *known == session) {
            return Err("the DevTools session exists already".to_owned());
        }
        self.adopt(page);
        page.initialize_runtime_inspector_session(Some(session.clone()), &[]);
        let (commands, inbox) = mpsc::unbounded_channel::<String>();
        tokio::task::spawn_local(run_session(session.clone(), Arc::clone(&self.current), inbox, Arc::clone(&sink)));
        register(&session, 0, sink, move |text| commands.send(text).is_ok());
        self.sessions.push(session);
        Ok(())
    }

    /// Closes a session.
    pub fn detach(&mut self, page: &mut Page, session: &str) {
        self.sessions.retain(|known| known != session);
        unregister(session);
        let _ = page.detach_runtime_inspector_session(Some(session));
    }

    /// Call between tab loop turns: a new document has a new V8 inspector, and
    /// every session connects to it again. The sessions are told, so the bridge
    /// can send its enabled domains again.
    pub fn sync(&mut self, page: &mut Page) {
        if self.sessions.is_empty() {
            return;
        }
        if self.agent == Some(page.renderer_devtools_agent_token()) {
            return;
        }
        self.adopt(page);
        for session in &self.sessions {
            page.initialize_runtime_inspector_session(Some(session.clone()), &[]);
            let sink = with_sessions(|sessions| sessions.get(session.as_str()).map(|entry| Arc::clone(&entry.sink)));
            if let Some(sink) = sink {
                sink(json!({"method": "Aries.sessionReset", "params": {}}).to_string());
            }
        }
    }

    /// The tab closes: its sessions end.
    pub fn close(&mut self) {
        for session in self.sessions.drain(..) {
            let sink = with_sessions(|sessions| sessions.remove(&session).map(|entry| entry.sink));
            if let Some(sink) = sink {
                sink(json!({"method": "Inspector.detached", "params": {"reason": "target_closed"}}).to_string());
            }
        }
    }
}

/// Runs the commands of one session until it closes.
async fn run_session(
    name: String,
    current: Arc<Mutex<Current>>,
    mut inbox: mpsc::UnboundedReceiver<String>,
    sink: Sink,
) {
    while let Some(text) = inbox.recv().await {
        let Ok(message) = serde_json::from_str::<Value>(&text) else { continue };
        let Some(id) = message.get("id").and_then(Value::as_i64) else { continue };
        let method = message.get("method").and_then(Value::as_str).unwrap_or_default().to_owned();
        if method.starts_with("Aries.") {
            handle_local(&method, id, &sink);
            continue;
        }
        let Ok(call_id) = i32::try_from(id) else {
            sink(error_reply(id, "the command id is out of range"));
            continue;
        };
        let (endpoint, attachment) = {
            let current = current.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            (current.endpoint.clone(), current.attachment)
        };
        let (Some(endpoint), Some(attachment)) = (endpoint, attachment) else {
            sink(error_reply(id, "the page is not ready for DevTools"));
            continue;
        };
        let (answer_tx, answer_rx) = oneshot::channel();
        let response = RendererRuntimeInspectorResponseSender::new(call_id, answer_tx);
        let pending = PendingRuntimeInspectorCommandDispatch::start_io(
            &endpoint,
            attachment,
            Some(name.clone()),
            text,
            Some(response),
        );
        let sink = Arc::clone(&sink);
        tokio::task::spawn_local(async move {
            let (dispatched, answer) = tokio::join!(pending.wait(), answer_rx);
            match (dispatched, answer) {
                (_, Ok(completion)) => {
                    for message in completion.output.into_messages() {
                        sink(message.into_v8_inspector_message().to_string());
                    }
                }
                (Err(error), Err(_)) => sink(error_reply(id, &format!("{error:#}"))),
                (Ok(_), Err(_)) => sink(error_reply(id, "the page dropped the command")),
            }
        });
    }
}

fn error_reply(id: i64, message: &str) -> String {
    json!({"id": id, "error": {"code": -32000, "message": message}}).to_string()
}

/// The `Aries.*` commands: the timeline recorder of this process.
fn handle_local(method: &str, id: i64, sink: &Sink) {
    match method {
        "Aries.traceStart" => {
            aries_trace::timeline::start();
            sink(json!({"id": id, "result": {"startTime": aries_trace::timeline::now_us()}}).to_string());
        }
        "Aries.traceStop" => {
            let recording = aries_trace::timeline::stop();
            let pid = std::process::id();
            // The events travel in chunks of a few hundred, as `Aries.traceData`.
            for chunk in recording.events.chunks(400) {
                let body: Vec<String> = chunk.iter().map(|event| aries_trace::timeline::to_json(event, pid)).collect();
                sink(format!("{{\"method\":\"Aries.traceData\",\"params\":{{\"value\":[{}]}}}}", body.join(",")));
            }
            sink(
                json!({"id": id, "result": {
                    "dropped": recording.dropped,
                    "startTime": recording.start_us,
                    "endTime": aries_trace::timeline::now_us(),
                    "pid": pid,
                    "events": recording.events.len(),
                }})
                .to_string(),
            );
        }
        _ => sink(error_reply(id, &format!("'{method}' wasn't found"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_routes_commands_and_checks_the_owner() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink_seen = Arc::clone(&seen);
        let sink: Sink = Arc::new(move |text| sink_seen.lock().unwrap().push(text));
        let commands = Arc::new(Mutex::new(Vec::<String>::new()));
        let command_log = Arc::clone(&commands);
        register("dt-test", 7, sink, move |text| {
            command_log.lock().unwrap().push(text);
            true
        });
        assert!(dispatch("dt-test", "{\"id\":1}".to_owned()).is_ok());
        assert_eq!(commands.lock().unwrap().as_slice(), ["{\"id\":1}"]);
        // Another process cannot speak for the session.
        deliver_from_renderer(8, "dt-test", "forged".to_owned());
        deliver_from_renderer(7, "dt-test", "real".to_owned());
        assert_eq!(seen.lock().unwrap().as_slice(), ["real"]);
        assert!(!is_paused(7));
        deliver_from_renderer(7, "dt-test", r#"{"method":"Debugger.paused","params":{}}"#.to_owned());
        assert!(is_paused(7) && !is_paused(8));
        deliver_from_renderer(7, "dt-test", r#"{"method":"Debugger.resumed","params":{}}"#.to_owned());
        assert!(!is_paused(7));
        close_owner(7);
        assert!(dispatch("dt-test", "{}".to_owned()).is_err());
        assert!(seen.lock().unwrap().last().unwrap().contains("Inspector.detached"));
    }

    #[test]
    fn local_trace_commands_answer_in_order() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink_seen = Arc::clone(&seen);
        let sink: Sink = Arc::new(move |text| sink_seen.lock().unwrap().push(text));
        handle_local("Aries.traceStart", 1, &sink);
        aries_trace::timeline::instant("devtools.timeline", "DrawFrame", "");
        handle_local("Aries.traceStop", 2, &sink);
        let seen = seen.lock().unwrap();
        assert!(seen[0].contains("\"id\":1"));
        assert!(seen[1].contains("Aries.traceData") && seen[1].contains("DrawFrame"));
        assert!(seen[2].contains("\"id\":2") && seen[2].contains("\"events\":1"));
    }
}
