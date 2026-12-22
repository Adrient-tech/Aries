//! One DevTools WebSocket attached to one tab.
//!
//! Commands go one of five ways:
//!
//! - **V8's inspector** (`Debugger`, `Profiler`, `HeapProfiler`, `Runtime`):
//!   the session opens an inspector session on the page and forwards the
//!   frontend's text unchanged. Its answers and notifications come back through
//!   a channel, so a page that is paused at a breakpoint still gets
//!   `Debugger.resume` and `Runtime.getProperties`.
//! - **The page agent** (`agent.js`: DOM, CSS, Network, Console, Page,
//!   storage): each command is a script run in the tab. Between commands the
//!   session drains the agent's event queue every 250 ms. While the page is
//!   paused it cannot run scripts, so these commands fail fast.
//! - **The window** (navigate, reload, screenshots, emulation, the engine's
//!   own DOM debugger).
//! - **This file** (`Tracing`, `IO`, screencast, the bookkeeping that keeps
//!   the frontend's two halves of the protocol consistent).
//! - An error naming what the engine cannot do.
//!
//! The two halves share the frontend. Object ids tell them apart: V8's start
//! with `{`, the agent's with `o`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::emulation::Emulation;
use crate::tracing::{self, NetworkRecord, TraceInputs};
use crate::{InspectorSink, TabDelegate};

const AGENT: &str = include_str!("agent.js");
/// Scripts of the bridge itself. V8 must not stop in them and the person does not read them.
const AGENT_SCRIPT: &str = "aries-devtools-agent.js";
const BLACKBOX_PATTERN: &str = "aries-devtools-agent\\.js";
/// Ids of commands the session sends to V8 on its own count down from here.
const FIRST_INTERNAL_ID: i64 = -1_000_000;
/// Longest the session waits for the page to answer `Tracing.end`.
const TRACE_END_TIMEOUT: Duration = Duration::from_secs(15);

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// Commands whose last value V8 keeps; they are sent again to a new V8 session.
const STATE_COMMANDS: &[&str] = &[
    "Runtime.enable",
    "Runtime.setAsyncCallStackDepth",
    "Debugger.enable",
    "Debugger.setAsyncCallStackDepth",
    "Debugger.setPauseOnExceptions",
    "Debugger.setBreakpointsActive",
    "Debugger.setSkipAllPauses",
    "Profiler.enable",
    "Profiler.setSamplingInterval",
    "HeapProfiler.enable",
];

/// What to do with the answer of a command the session sent to V8 itself.
enum Internal {
    /// Replayed state or housekeeping: nobody waits for the answer.
    Ignore,
    /// A node of the page, wanted as an agent node id; then run `method` for the frontend.
    NodeFromObject { frontend_id: Value, method: String, params: Value },
    /// An agent object, made into a V8 object for `DOMDebugger.getEventListeners`.
    ListenersObject { frontend_id: Value, params: Value },
    /// `Debugger.setBreakpointByUrl` and friends: remember the breakpoint to set it again after a reload.
    Breakpoint { text: String },
    /// `Profiler.start` of a recording.
    ProfilerStart,
    /// `Profiler.stop` of a recording.
    ProfilerStop,
    /// `Aries.traceStart`.
    EngineStart,
    /// `Aries.traceStop`.
    EngineStop,
}

/// A running `Tracing` recording.
struct Trace {
    stream: bool,
    start_us: Option<f64>,
    profile_failed: bool,
    network: HashMap<String, NetworkRecord>,
    engine_events: Vec<Value>,
    finishing: Option<Finishing>,
}

struct Finishing {
    deadline: Instant,
    profile: Option<Option<Value>>,
    engine: Option<(f64, u32)>,
    agent_events: Vec<Value>,
    agent_anchor: Option<(f64, f64)>,
    end_wall_us: f64,
}

struct Screencast {
    waiting_for_ack: bool,
    session_id: i64,
}

struct Session {
    delegate: Arc<dyn TabDelegate>,
    tab: u64,
    name: String,
    sink: InspectorSink,
    attached: bool,
    paused: bool,
    seen_document: bool,
    default_context: Option<i64>,
    state: BTreeMap<String, String>,
    breakpoints: BTreeMap<String, String>,
    dom_debugger: BTreeMap<String, String>,
    blackbox: Vec<String>,
    internal: HashMap<i64, Internal>,
    next_internal: i64,
    emulation: Emulation,
    trace: Option<Trace>,
    streams: HashMap<String, (String, usize)>,
    screencast: Option<Screencast>,
    next_stream: u64,
}

pub(crate) async fn run(mut socket: WebSocket, delegate: Arc<dyn TabDelegate>, tab: u64) {
    let (v8_tx, mut v8_rx) = mpsc::unbounded_channel::<String>();
    let sink: InspectorSink = Arc::new(move |text| {
        let _ = v8_tx.send(text);
    });
    let name = format!("dt-{}", NEXT_SESSION.fetch_add(1, Ordering::Relaxed));
    let mut session = Session::new(delegate, tab, name, sink);
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    let mut screencast_clock = tokio::time::interval(Duration::from_millis(400));
    let mut out: Vec<String> = Vec::new();
    loop {
        tokio::select! {
            message = socket.recv() => {
                let Some(Ok(message)) = message else { break };
                match message {
                    Message::Text(text) => {
                        if let Ok(request) = serde_json::from_str::<Value>(text.as_str()) {
                            session.command(request, text.as_str(), &mut out).await;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            Some(text) = v8_rx.recv() => session.from_v8(text, &mut out).await,
            _ = ticker.tick() => session.tick(&mut out).await,
            _ = screencast_clock.tick(), if session.screencast.is_some() => session.screencast_frame(&mut out).await,
        }
        for message in out.drain(..) {
            if socket.send(Message::Text(message.into())).await.is_err() {
                session.close().await;
                return;
            }
        }
    }
    session.close().await;
}

fn reply(id: &Value, result: Value) -> String {
    json!({"id": id, "result": result}).to_string()
}

fn failure(id: &Value, code: i64, message: &str) -> String {
    json!({"id": id, "error": {"code": code, "message": message}}).to_string()
}

fn event(method: &str, params: Value) -> String {
    json!({"method": method, "params": params}).to_string()
}

fn is_agent_object(id: &str) -> bool {
    id.strip_prefix('o').is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The object id a Runtime or DOM command is about, if it names one.
fn object_id_of(params: &Value) -> Option<&str> {
    ["objectId", "promiseObjectId"].iter().find_map(|key| params.get(key).and_then(Value::as_str))
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    out
}

fn now_wall_us() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1_000_000.0)
}

/// What a command comes to: a reply to send, or an answer that arrives later.
enum Outcome {
    Done(Result<Value, (i64, String)>),
    Later,
}

fn fail<T>(message: impl Into<String>) -> Result<T, (i64, String)> {
    Err((-32000, message.into()))
}

impl Session {
    fn new(delegate: Arc<dyn TabDelegate>, tab: u64, name: String, sink: InspectorSink) -> Self {
        Self {
            delegate,
            tab,
            name,
            sink,
            attached: false,
            paused: false,
            seen_document: false,
            default_context: None,
            state: BTreeMap::new(),
            breakpoints: BTreeMap::new(),
            dom_debugger: BTreeMap::new(),
            blackbox: Vec::new(),
            internal: HashMap::new(),
            next_internal: FIRST_INTERNAL_ID,
            emulation: Emulation::default(),
            trace: None,
            streams: HashMap::new(),
            screencast: None,
            next_stream: 1,
        }
    }

    // ---- the window ---------------------------------------------------------------------

    async fn blocking<T: Send + 'static>(&self, work: impl FnOnce(Arc<dyn TabDelegate>) -> T + Send + 'static) -> Result<T, String> {
        let delegate = Arc::clone(&self.delegate);
        tokio::task::spawn_blocking(move || work(delegate)).await.map_err(|error| error.to_string())
    }

    /// Opens the V8 session on first use.
    async fn ensure_attached(&mut self) -> Result<(), String> {
        if self.attached {
            return Ok(());
        }
        let (tab, name, sink) = (self.tab, self.name.clone(), Arc::clone(&self.sink));
        self.blocking(move |delegate| delegate.inspector_attach(tab, &name, sink)).await??;
        self.attached = true;
        Ok(())
    }

    /// Sends text to V8 as it is.
    fn dispatch(&self, text: &str) -> Result<(), String> {
        self.delegate.inspector_dispatch(&self.name, text)
    }

    /// A command of the session's own, with an id from the internal range.
    fn send_internal(&mut self, method: &str, params: Value, then: Internal) -> Result<(), String> {
        let id = self.next_internal;
        self.next_internal -= 1;
        self.internal.insert(id, then);
        let text = json!({"id": id, "method": method, "params": params}).to_string();
        let sent = self.dispatch(&text);
        if sent.is_err() {
            self.internal.remove(&id);
        }
        sent
    }

    // ---- frontend commands -------------------------------------------------------------

    async fn command(&mut self, request: Value, raw: &str, out: &mut Vec<String>) {
        let id = request["id"].clone();
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        match self.route(&id, &method, &params, raw, out).await {
            Outcome::Done(Ok(result)) => out.push(reply(&id, result)),
            Outcome::Done(Err((code, message))) => out.push(failure(&id, code, &message)),
            Outcome::Later => {}
        }
    }

    async fn route(&mut self, id: &Value, method: &str, params: &Value, raw: &str, out: &mut Vec<String>) -> Outcome {
        let domain = method.split('.').next().unwrap_or_default();
        match (domain, method) {
            (_, "Page.navigate") | (_, "Page.reload") | (_, "Page.bringToFront") => Outcome::Done(self.window_page(method, params).await),
            (_, "Page.captureScreenshot") => Outcome::Done(self.screenshot(params).await),
            (_, "Page.startScreencast") => {
                self.screencast = Some(Screencast { waiting_for_ack: false, session_id: 0 });
                Outcome::Done(Ok(json!({})))
            }
            (_, "Page.stopScreencast") => {
                self.screencast = None;
                Outcome::Done(Ok(json!({})))
            }
            (_, "Page.screencastFrameAck") => {
                if let Some(screencast) = &mut self.screencast {
                    screencast.waiting_for_ack = false;
                }
                Outcome::Done(Ok(json!({})))
            }
            ("Emulation", _) => Outcome::Done(self.emulation_command(method, params).await),
            ("Tracing", _) => Outcome::Done(self.tracing_command(method, params).await),
            (_, "Network.loadNetworkResource") => Outcome::Done(self.load_network_resource(params, out).await),
            (_, "IO.read") => Outcome::Done(self.stream_read(params)),
            (_, "IO.close") => {
                if let Some(handle) = params["handle"].as_str() {
                    self.streams.remove(handle);
                }
                Outcome::Done(Ok(json!({})))
            }
            ("DOMDebugger", _) => self.dom_debugger_command(id, method, params).await,
            ("Debugger" | "Profiler" | "HeapProfiler", _) => self.v8_command(id, method, params, raw).await,
            ("Runtime", _) => {
                if object_id_of(params).is_some_and(is_agent_object) {
                    return Outcome::Done(self.agent_command(method, params, out).await);
                }
                if method == "Runtime.releaseObjectGroup" {
                    // Both halves may hold objects of the group.
                    let _ = self.agent_command(method, params, out).await;
                }
                self.v8_command(id, method, params, raw).await
            }
            ("DOM" | "Overlay", "DOM.requestNode" | "DOM.describeNode")
                if object_id_of(params).is_some_and(|object| !is_agent_object(object)) =>
            {
                self.node_from_v8_object(id, method, params).await
            }
            _ => Outcome::Done(self.agent_command(method, params, out).await),
        }
    }

    // ---- V8 -------------------------------------------------------------------------------

    async fn v8_command(&mut self, id: &Value, method: &str, params: &Value, raw: &str) -> Outcome {
        if !id.is_i64() {
            return Outcome::Done(fail("the command id must be an integer"));
        }
        if let Err(message) = self.ensure_attached().await {
            return Outcome::Done(fail(message));
        }
        let mut text = raw.to_owned();
        match method {
            "Debugger.setBlackboxPatterns" => {
                self.blackbox = params["patterns"]
                    .as_array()
                    .map(|patterns| patterns.iter().filter_map(|pattern| pattern.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                text = self.blackbox_command(id.as_i64().unwrap_or(0));
            }
            "Debugger.removeBreakpoint" => {
                if let Some(breakpoint) = params["breakpointId"].as_str() {
                    self.breakpoints.remove(breakpoint);
                }
            }
            "Debugger.disable" => {
                self.state.remove("Debugger.enable");
                self.paused = false;
            }
            "Runtime.disable" => {
                self.state.remove("Runtime.enable");
            }
            "Profiler.disable" => {
                self.state.remove("Profiler.enable");
            }
            "HeapProfiler.disable" => {
                self.state.remove("HeapProfiler.enable");
            }
            _ => {}
        }
        if STATE_COMMANDS.contains(&method) {
            self.state.insert(method.to_owned(), raw.to_owned());
        }
        if matches!(method, "Debugger.setBreakpointByUrl" | "Debugger.setInstrumentationBreakpoint") {
            // The answer names the breakpoint; it is set again if the document is replaced.
            self.internal.insert(id.as_i64().unwrap_or(0), Internal::Breakpoint { text: raw.to_owned() });
        }
        if let Err(message) = self.dispatch(&text) {
            self.internal.remove(&id.as_i64().unwrap_or(0));
            return Outcome::Done(fail(message));
        }
        if method == "Debugger.enable" {
            // Never stop in the bridge's own script, and step over it.
            let patterns = self.blackbox_command(self.next_internal);
            let id = self.next_internal;
            self.next_internal -= 1;
            self.internal.insert(id, Internal::Ignore);
            let _ = self.dispatch(&patterns);
        }
        Outcome::Later
    }

    fn blackbox_command(&self, id: i64) -> String {
        let mut patterns = self.blackbox.clone();
        patterns.push(BLACKBOX_PATTERN.to_owned());
        json!({"id": id, "method": "Debugger.setBlackboxPatterns", "params": {"patterns": patterns}}).to_string()
    }

    /// A message from V8's session (an answer or a notification).
    async fn from_v8(&mut self, text: String, out: &mut Vec<String>) {
        let Ok(message) = serde_json::from_str::<Value>(&text) else { return };
        if let Some(id) = message.get("id").and_then(Value::as_i64) {
            self.v8_answer(id, message, text, out).await;
            return;
        }
        let Some(method) = message["method"].as_str() else { return };
        match method {
            "Aries.sessionReset" => {
                self.reset(out).await;
                return;
            }
            "Aries.traceData" => {
                if let Some(trace) = &mut self.trace {
                    if let Some(events) = message["params"]["value"].as_array() {
                        trace.engine_events.extend(events.iter().cloned());
                    }
                }
                return;
            }
            "Inspector.detached" => {
                self.attached = false;
                self.paused = false;
            }
            "Debugger.paused" => self.paused = true,
            "Debugger.resumed" => self.paused = false,
            "Runtime.executionContextCreated" => {
                let context = &message["params"]["context"];
                if context["auxData"]["isDefault"].as_bool() == Some(true) {
                    self.default_context = context["id"].as_i64();
                }
            }
            // The page agent reports console calls and uncaught errors with objects the agent keeps.
            "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" => return,
            "Debugger.scriptParsed" | "Debugger.scriptFailedToParse" => {
                if message["params"]["url"].as_str().is_some_and(|url| url.contains(AGENT_SCRIPT)) {
                    return;
                }
            }
            _ => {}
        }
        out.push(text);
    }

    async fn v8_answer(&mut self, id: i64, message: Value, text: String, out: &mut Vec<String>) {
        let internal = self.internal.remove(&id);
        let failed = message.get("error").is_some();
        match internal {
            None => out.push(text),
            Some(Internal::Ignore) => {}
            Some(Internal::Breakpoint { text: command }) => {
                if let Some(breakpoint) = message["result"]["breakpointId"].as_str() {
                    self.breakpoints.insert(breakpoint.to_owned(), command);
                }
                out.push(text);
            }
            Some(Internal::NodeFromObject { frontend_id, method, params }) => {
                let node = message["result"]["result"]["value"].as_i64().unwrap_or(0);
                if failed || node == 0 {
                    out.push(failure(&frontend_id, -32000, "The object is not a node of this page"));
                } else if method == "DOM.requestNode" {
                    out.push(reply(&frontend_id, json!({"nodeId": node})));
                } else {
                    let mut params = params;
                    params["nodeId"] = json!(node);
                    if let Some(object) = params.as_object_mut() {
                        object.remove("objectId");
                    }
                    match self.agent_command(&method, &params, out).await {
                        Ok(result) => out.push(reply(&frontend_id, result)),
                        Err((code, message)) => out.push(failure(&frontend_id, code, &message)),
                    }
                }
            }
            Some(Internal::ListenersObject { frontend_id, params }) => {
                let object = message["result"]["result"]["objectId"].as_str().map(str::to_owned);
                let Some(object) = object.filter(|_| !failed) else {
                    out.push(failure(&frontend_id, -32000, "Could not find the object"));
                    return;
                };
                let result = self.engine_listeners(&object, &params).await;
                match result {
                    Ok(result) => out.push(reply(&frontend_id, result)),
                    Err((code, message)) => out.push(failure(&frontend_id, code, &message)),
                }
            }
            Some(Internal::ProfilerStart) => {
                if failed {
                    if let Some(trace) = &mut self.trace {
                        trace.profile_failed = true;
                    }
                }
            }
            Some(Internal::EngineStart) => {
                if let Some(trace) = &mut self.trace {
                    trace.start_us = message["result"]["startTime"].as_f64();
                }
            }
            Some(Internal::ProfilerStop) => {
                let profile = message["result"].get("profile").cloned();
                if let Some(finishing) = self.trace.as_mut().and_then(|trace| trace.finishing.as_mut()) {
                    finishing.profile = Some(profile);
                }
                self.finish_trace_if_ready(out);
            }
            Some(Internal::EngineStop) => {
                let end = message["result"]["endTime"].as_f64().unwrap_or(0.0);
                let pid = message["result"]["pid"].as_u64().unwrap_or(0) as u32;
                if let Some(finishing) = self.trace.as_mut().and_then(|trace| trace.finishing.as_mut()) {
                    finishing.engine = Some((end, pid));
                }
                self.finish_trace_if_ready(out);
            }
        }
    }

    /// The page got a new V8 inspector (a new document, or a new process): its
    /// state is sent again, and the frontend is told what it must forget.
    async fn reset(&mut self, out: &mut Vec<String>) {
        self.paused = false;
        self.seen_document = false;
        self.internal.retain(|_, pending| matches!(pending, Internal::Ignore));
        for command in self.replay_commands() {
            let id = self.next_internal;
            self.next_internal -= 1;
            self.internal.insert(id, Internal::Ignore);
            let _ = self.dispatch(&command_with_id(&command, id));
        }
        for text in self.dom_debugger.values().cloned().collect::<Vec<_>>() {
            let _ = self.dom_debugger_request(&text).await;
        }
        if self.emulation.window_state() != "{}" {
            let state = self.emulation.window_state();
            let tab = self.tab;
            let _ = self.blocking(move |delegate| delegate.emulate(tab, &state)).await;
        }
        out.push(event("Runtime.executionContextsCleared", json!({})));
        out.push(event("Debugger.globalObjectCleared", json!({})));
        out.push(event("DOM.documentUpdated", json!({})));
    }

    fn replay_commands(&self) -> Vec<String> {
        let mut commands = Vec::new();
        for method in STATE_COMMANDS {
            if let Some(text) = self.state.get(*method) {
                commands.push(text.clone());
            }
        }
        if self.state.contains_key("Debugger.enable") {
            commands.push(self.blackbox_command(0));
        }
        commands.extend(self.breakpoints.values().cloned());
        commands
    }

    // ---- the page agent -------------------------------------------------------------------

    /// Runs `script` in the page; installs the agent first when the document has none.
    async fn agent_script(&mut self, script: String) -> Result<Value, String> {
        if self.paused {
            return Err("Execution is paused at a breakpoint; resume to use the page".to_owned());
        }
        let tab = self.tab;
        let value = self.blocking(move |delegate| delegate.evaluate(tab, &script)).await??;
        Ok(normalize(value))
    }

    async fn install_agent(&mut self) -> Result<(), String> {
        let script = format!("{AGENT}\n//# sourceURL={AGENT_SCRIPT}");
        self.agent_script(script).await?;
        if let Some(agent) = self.emulation.user_agent().cloned() {
            let call = agent_call_script("Emulation.setUserAgentOverride", &agent);
            let _ = self.agent_script(call).await;
        }
        // A tiny script of its own for DOM breakpoints: it must not be blackboxed.
        let hook = "(()=>{window.__ariesDT.domBreak=function(){debugger;};})()\n//# sourceURL=aries-dom-breakpoint.js";
        let _ = self.agent_script(hook.to_owned()).await;
        Ok(())
    }

    /// One agent command. Events the command produced go out first.
    async fn agent_call(&mut self, method: &str, params: &Value, out: &mut Vec<String>) -> Result<Value, String> {
        let script = agent_call_script(method, params);
        let mut answer = self.agent_script(script.clone()).await?;
        if answer["missing"].as_bool() == Some(true) {
            let replaced = self.seen_document;
            self.install_agent().await?;
            if replaced {
                self.document_replaced(out);
            }
            answer = self.agent_script(script).await?;
        }
        self.seen_document = true;
        self.take_events(&answer["events"], out);
        Ok(answer["r"].clone())
    }

    async fn agent_command(&mut self, method: &str, params: &Value, out: &mut Vec<String>) -> Result<Value, (i64, String)> {
        let reply = self.agent_call(method, params, out).await.map_err(|message| (-32000, message))?;
        if let Some(error) = reply.get("error") {
            let code = error["code"].as_i64().unwrap_or(-32000);
            return Err((code, error["message"].as_str().unwrap_or("error").to_owned()));
        }
        Ok(reply.get("result").cloned().unwrap_or_else(|| json!({})))
    }

    fn document_replaced(&mut self, out: &mut Vec<String>) {
        out.push(event("Runtime.executionContextsCleared", json!({})));
        out.push(event("DOM.documentUpdated", json!({})));
    }

    /// Forwards the agent's events. The agent's script events and execution contexts
    /// are V8's business; console calls get V8's default context.
    fn take_events(&mut self, events: &Value, out: &mut Vec<String>) {
        for item in events.as_array().into_iter().flatten() {
            let Some(method) = item["method"].as_str() else { continue };
            let mut params = item["params"].clone();
            if method.starts_with("Debugger.") || method == "Runtime.executionContextCreated" {
                continue;
            }
            if let (Some(context), Some(object)) = (self.default_context, params.as_object_mut()) {
                if object.contains_key("executionContextId") {
                    object.insert("executionContextId".to_owned(), json!(context));
                }
            }
            self.note_network(method, &params);
            out.push(event(method, params));
        }
    }

    async fn tick(&mut self, out: &mut Vec<String>) {
        if let Some(finishing) = self.trace.as_ref().and_then(|trace| trace.finishing.as_ref()) {
            if Instant::now() > finishing.deadline {
                self.finish_trace(out);
            }
        }
        if !self.seen_document || self.paused {
            return;
        }
        let script = "(()=>{const a=window.__ariesDT;return a?{events:a.drain()}:{missing:true};})()".to_owned();
        let Ok(answer) = self.agent_script(script).await else { return };
        if answer["missing"].as_bool() == Some(true) {
            if self.install_agent().await.is_ok() {
                self.document_replaced(out);
            }
            return;
        }
        self.take_events(&answer["events"], out);
    }

    // ---- the window ---------------------------------------------------------------------

    async fn window_page(&mut self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        let tab = self.tab;
        match method {
            "Page.navigate" => {
                let url = params["url"].as_str().unwrap_or_default().to_owned();
                let ok = self.blocking(move |delegate| delegate.navigate(tab, &url)).await.unwrap_or(false);
                if ok { Ok(json!({"frameId": "main", "loaderId": "l1"})) } else { fail("navigation failed") }
            }
            "Page.reload" => {
                let ok = self.blocking(move |delegate| delegate.reload(tab)).await.unwrap_or(false);
                if ok { Ok(json!({})) } else { fail("reload failed") }
            }
            _ => {
                let _ = self.blocking(move |delegate| delegate.activate(tab)).await;
                Ok(json!({}))
            }
        }
    }

    async fn capture(&mut self, full_page: bool) -> Result<Vec<u8>, (i64, String)> {
        let tab = self.tab;
        match self.blocking(move |delegate| delegate.capture(tab, full_page)).await {
            Ok(Ok(png)) => Ok(png),
            Ok(Err(message)) | Err(message) => fail(message),
        }
    }

    async fn screenshot(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let full_page = params["captureBeyondViewport"].as_bool().unwrap_or(false);
        let png = self.capture(full_page).await?;
        Ok(json!({"data": base64(&png)}))
    }

    async fn screencast_frame(&mut self, out: &mut Vec<String>) {
        let Some(screencast) = &mut self.screencast else { return };
        if screencast.waiting_for_ack {
            return;
        }
        screencast.waiting_for_ack = true;
        screencast.session_id += 1;
        let session_id = screencast.session_id;
        match self.capture(false).await {
            Ok(png) => {
                let (width, height) = self.emulation.viewport().unwrap_or((0.0, 0.0));
                out.push(event(
                    "Page.screencastFrame",
                    json!({
                        "data": base64(&png),
                        "metadata": {
                            "offsetTop": 0, "pageScaleFactor": 1, "deviceWidth": width, "deviceHeight": height,
                            "scrollOffsetX": 0, "scrollOffsetY": 0, "timestamp": now_wall_us() / 1_000_000.0,
                        },
                        "sessionId": session_id,
                    }),
                ));
            }
            Err(_) => {
                if let Some(screencast) = &mut self.screencast {
                    screencast.waiting_for_ack = false;
                }
            }
        }
    }

    // ---- Emulation ----------------------------------------------------------------------

    async fn apply_emulation(&mut self) -> Result<(), (i64, String)> {
        let (tab, state) = (self.tab, self.emulation.window_state());
        match self.blocking(move |delegate| delegate.emulate(tab, &state)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(message)) | Err(message) => fail(message),
        }
    }

    async fn emulation_command(&mut self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "Emulation.canEmulate" => Ok(json!({"result": true})),
            "Emulation.setDeviceMetricsOverride" => {
                self.emulation.set_device_metrics(params).map_err(|message| (-32602, message))?;
                self.apply_emulation().await?;
                Ok(json!({}))
            }
            "Emulation.clearDeviceMetricsOverride" => {
                self.emulation.clear_device_metrics();
                self.apply_emulation().await?;
                Ok(json!({}))
            }
            "Emulation.setTouchEmulationEnabled" => {
                self.emulation.set_touch(params);
                self.apply_emulation().await?;
                Ok(json!({}))
            }
            "Emulation.setEmitTouchEventsForMouse" => {
                if params["enabled"].as_bool() == Some(true) {
                    return fail("Turning mouse input into touch events is not supported by this engine");
                }
                Ok(json!({}))
            }
            "Emulation.setUserAgentOverride" => {
                self.emulation.set_user_agent(params);
                let mut ignored = Vec::new();
                let agent = self.emulation.user_agent().cloned().unwrap_or_else(|| json!({"userAgent": "", "platform": ""}));
                if self.seen_document {
                    self.agent_command("Emulation.setUserAgentOverride", &agent, &mut ignored).await?;
                }
                Ok(json!({}))
            }
            "Emulation.setEmulatedMedia" => {
                let applied = self.emulation.set_media(params);
                self.apply_emulation().await?;
                applied.map(|()| json!({})).map_err(|message| (-32000, message))
            }
            "Emulation.setEmulatedVisionDeficiency" => {
                self.emulation.set_vision_deficiency(params["type"].as_str().unwrap_or("none"));
                self.apply_emulation().await?;
                Ok(json!({}))
            }
            "Emulation.setCPUThrottlingRate" => {
                if params["rate"].as_f64().unwrap_or(1.0) <= 1.0 {
                    Ok(json!({}))
                } else {
                    fail("CPU throttling is not supported by this engine")
                }
            }
            "Emulation.setScriptExecutionDisabled" if params["value"].as_bool() == Some(true) => {
                fail("Turning scripts off for a page that is open is not supported by this engine")
            }
            "Emulation.setFocusEmulationEnabled" if params["enabled"].as_bool() == Some(true) => {
                fail("Focus emulation is not supported by this engine")
            }
            "Emulation.setScriptExecutionDisabled" | "Emulation.setFocusEmulationEnabled" => Ok(json!({})),
            _ => Err((-32601, format!("'{method}' is not supported by this engine"))),
        }
    }

    // ---- DOMDebugger ----------------------------------------------------------------------

    async fn dom_debugger_request(&mut self, request: &str) -> Result<Value, String> {
        let (tab, request) = (self.tab, request.to_owned());
        self.blocking(move |delegate| delegate.dom_debugger(tab, &request)).await?
    }

    async fn dom_debugger_command(&mut self, id: &Value, method: &str, params: &Value) -> Outcome {
        let mut ignored = Vec::new();
        let session = self.name.clone();
        let result: Result<Value, (i64, String)> = match method {
            "DOMDebugger.setEventListenerBreakpoint" | "DOMDebugger.removeEventListenerBreakpoint" => {
                if let Err(message) = self.ensure_attached().await {
                    return Outcome::Done(fail(message));
                }
                let enabled = method.starts_with("DOMDebugger.set");
                let request = json!({
                    "op": "eventListener", "session": session, "enabled": enabled,
                    "eventName": params["eventName"], "targetName": params["targetName"],
                })
                .to_string();
                let key = format!("listener:{}:{}", params["eventName"], params["targetName"]);
                self.dom_debugger_state(&key, &request, enabled);
                self.dom_debugger_request(&request).await.map_err(|message| (-32000, message))
            }
            "DOMDebugger.setXHRBreakpoint" | "DOMDebugger.removeXHRBreakpoint" => {
                if let Err(message) = self.ensure_attached().await {
                    return Outcome::Done(fail(message));
                }
                let enabled = method.starts_with("DOMDebugger.set");
                let request = json!({"op": "xhr", "session": session, "enabled": enabled, "url": params["url"]}).to_string();
                let key = format!("xhr:{}", params["url"]);
                self.dom_debugger_state(&key, &request, enabled);
                self.dom_debugger_request(&request).await.map_err(|message| (-32000, message))
            }
            "DOMDebugger.setInstrumentationBreakpoint" => {
                let Some(name) = params["eventName"].as_str() else {
                    return Outcome::Done(fail("Event name is empty"));
                };
                if !matches!(name, "beforeScriptExecution" | "beforeScriptWithSourceMapExecution") {
                    return Outcome::Done(fail(format!("The instrumentation breakpoint '{name}' is not supported by this engine")));
                }
                // V8 has this one itself. Its answer names the breakpoint.
                let text = json!({"id": id, "method": "Debugger.setInstrumentationBreakpoint", "params": {"instrumentation": name}}).to_string();
                return self.v8_command(id, "Debugger.setInstrumentationBreakpoint", &json!({"instrumentation": name}), &text).await;
            }
            "DOMDebugger.removeInstrumentationBreakpoint" => {
                // Remove the V8 breakpoint set for this instrumentation, if one is known.
                let name = params["eventName"].as_str().unwrap_or_default();
                let found = self.breakpoints.iter().find(|(_, text)| text.contains(name)).map(|(breakpoint, _)| breakpoint.clone());
                match found {
                    Some(breakpoint) => {
                        let text = json!({"id": id, "method": "Debugger.removeBreakpoint", "params": {"breakpointId": breakpoint}}).to_string();
                        return self.v8_command(id, "Debugger.removeBreakpoint", &json!({"breakpointId": breakpoint}), &text).await;
                    }
                    None => Ok(json!({})),
                }
            }
            "DOMDebugger.getEventListeners" => {
                let Some(object) = params["objectId"].as_str() else {
                    return Outcome::Done(fail("objectId is required"));
                };
                if let Err(message) = self.ensure_attached().await {
                    return Outcome::Done(fail(message));
                }
                if is_agent_object(object) {
                    // The engine wants V8's object: make one from the agent's.
                    let expression = format!("window.__ariesDT.objectFor({})", Value::String(object.to_owned()));
                    let sent = self.send_internal(
                        "Runtime.evaluate",
                        json!({"expression": expression, "objectGroup": "aries-listeners"}),
                        Internal::ListenersObject { frontend_id: id.clone(), params: params.clone() },
                    );
                    return match sent {
                        Ok(()) => Outcome::Later,
                        Err(message) => Outcome::Done(fail(message)),
                    };
                }
                self.engine_listeners(object, params).await
            }
            "DOMDebugger.setDOMBreakpoint" | "DOMDebugger.removeDOMBreakpoint" => {
                self.agent_command(method, params, &mut ignored).await
            }
            _ => Err((-32601, format!("'{method}' wasn't found"))),
        };
        Outcome::Done(result)
    }

    fn dom_debugger_state(&mut self, key: &str, request: &str, enabled: bool) {
        if enabled {
            self.dom_debugger.insert(key.to_owned(), request.to_owned());
        } else {
            self.dom_debugger.remove(key);
        }
    }

    async fn engine_listeners(&mut self, object: &str, params: &Value) -> Result<Value, (i64, String)> {
        let request = json!({
            "op": "getEventListeners", "session": self.name, "objectId": object,
            "depth": params.get("depth").and_then(Value::as_i64).unwrap_or(1),
            "pierce": params.get("pierce").and_then(Value::as_bool).unwrap_or(false),
        })
        .to_string();
        self.dom_debugger_request(&request).await.map_err(|message| (-32000, message))
    }

    /// `DOM.requestNode` and `DOM.describeNode` for an object V8 made: the page
    /// agent knows nodes by its own numbers, which the node tells when asked.
    async fn node_from_v8_object(&mut self, id: &Value, method: &str, params: &Value) -> Outcome {
        let Some(object) = object_id_of(params) else { return Outcome::Done(fail("objectId is required")) };
        if let Err(message) = self.ensure_attached().await {
            return Outcome::Done(fail(message));
        }
        let sent = self.send_internal(
            "Runtime.callFunctionOn",
            json!({
                "objectId": object,
                "functionDeclaration": "function(){return window.__ariesDT ? window.__ariesDT.nodeId(this) : 0;}",
                "returnByValue": true,
            }),
            Internal::NodeFromObject { frontend_id: id.clone(), method: method.to_owned(), params: params.clone() },
        );
        match sent {
            Ok(()) => Outcome::Later,
            Err(message) => Outcome::Done(fail(message)),
        }
    }

    // ---- Tracing --------------------------------------------------------------------------

    async fn tracing_command(&mut self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "Tracing.start" => self.trace_start(params).await,
            "Tracing.end" => self.trace_end().await,
            "Tracing.getCategories" => Ok(json!({"categories": [
                "devtools.timeline", "disabled-by-default-devtools.timeline", "disabled-by-default-v8.cpu_profiler",
                "v8.execute", "loading", "blink.user_timing",
            ]})),
            "Tracing.requestMemoryDump" => Ok(json!({"dumpGuid": "0", "success": false})),
            "Tracing.recordClockSyncMarker" => Ok(json!({})),
            _ => Err((-32601, format!("'{method}' wasn't found"))),
        }
    }

    async fn trace_start(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        if self.trace.is_some() {
            return fail("Tracing is already started");
        }
        self.ensure_attached().await.map_err(|message| (-32000, message))?;
        let mut ignored = Vec::new();
        self.trace = Some(Trace {
            stream: params["transferMode"].as_str() == Some("ReturnAsStream"),
            start_us: None,
            profile_failed: false,
            network: HashMap::new(),
            engine_events: Vec::new(),
            finishing: None,
        });
        let steps: [(&str, Value, Internal); 4] = [
            ("Profiler.enable", json!({}), Internal::Ignore),
            ("Profiler.setSamplingInterval", json!({"interval": 100}), Internal::Ignore),
            ("Profiler.start", json!({}), Internal::ProfilerStart),
            ("Aries.traceStart", json!({}), Internal::EngineStart),
        ];
        for (method, params, then) in steps {
            if let Err(message) = self.send_internal(method, params, then) {
                self.trace = None;
                return fail(message);
            }
        }
        // The agent's observers start now; a page that is paused has none.
        let _ = self.agent_call("Aries.traceStart", &json!({}), &mut ignored).await;
        Ok(json!({}))
    }

    async fn trace_end(&mut self) -> Result<Value, (i64, String)> {
        if self.trace.as_ref().is_none_or(|trace| trace.finishing.is_some()) {
            return fail("Tracing is not started");
        }
        let mut ignored = Vec::new();
        let (mut agent_events, mut agent_anchor) = (Vec::new(), None);
        // Stop the agent first: its clock reading anchors its events to the engine's.
        if let Ok(stopped) = self.agent_call("Aries.traceStop", &json!({}), &mut ignored).await {
            let result = &stopped["result"];
            agent_events = result["events"].as_array().cloned().unwrap_or_default();
            if let (Some(now), Some(origin)) = (result["now"].as_f64(), result["timeOrigin"].as_f64()) {
                agent_anchor = Some((now, origin));
            }
        }
        let end_wall_us = agent_anchor.map_or_else(now_wall_us, |(now, origin)| (origin + now) * 1000.0);
        if let Some(trace) = &mut self.trace {
            trace.finishing = Some(Finishing {
                deadline: Instant::now() + TRACE_END_TIMEOUT,
                profile: None,
                engine: None,
                agent_events,
                agent_anchor: agent_anchor.map(|(now, _)| (now, 0.0)),
                end_wall_us,
            });
        }
        let _ = self.send_internal("Profiler.stop", json!({}), Internal::ProfilerStop);
        let _ = self.send_internal("Aries.traceStop", json!({}), Internal::EngineStop);
        if let Some(finishing) = self.trace.as_mut().and_then(|trace| trace.finishing.as_mut()) {
            // A command that could not be sent will not answer.
            if self.internal.values().all(|pending| !matches!(pending, Internal::ProfilerStop)) {
                finishing.profile = Some(None);
            }
            if self.internal.values().all(|pending| !matches!(pending, Internal::EngineStop)) {
                finishing.engine = Some((0.0, std::process::id()));
            }
        }
        Ok(json!({}))
    }

    fn finish_trace_if_ready(&mut self, out: &mut Vec<String>) {
        let ready = self
            .trace
            .as_ref()
            .and_then(|trace| trace.finishing.as_ref())
            .is_some_and(|finishing| finishing.profile.is_some() && finishing.engine.is_some());
        if ready {
            self.finish_trace(out);
        }
    }

    /// Assembles the trace and sends it, as `Tracing.dataCollected` events or as a stream.
    fn finish_trace(&mut self, out: &mut Vec<String>) {
        let Some(trace) = self.trace.take() else { return };
        let Some(finishing) = trace.finishing else { return };
        let (engine_end_us, pid) = finishing.engine.unwrap_or((0.0, std::process::id()));
        let end_us = if engine_end_us > 0.0 { engine_end_us } else { trace.start_us.unwrap_or(0.0) };
        // The agent's `performance.now()` at its stop matches the engine's end clock.
        let agent_anchor = finishing.agent_anchor.map(|(now, _)| (now, end_us));
        // Network times are wall-clock microseconds: bring them onto the engine's clock too.
        let wall_to_mono = |wall_us: f64| end_us + (wall_us - finishing.end_wall_us);
        let mut network: Vec<NetworkRecord> = trace.network.into_values().collect();
        for record in &mut network {
            record.start_us = wall_to_mono(record.start_us);
            record.response_us = record.response_us.map(wall_to_mono);
            record.end_us = record.end_us.map(wall_to_mono);
        }
        let url = self
            .delegate
            .tabs()
            .into_iter()
            .find(|tab| tab.id == self.tab)
            .map(|tab| tab.url)
            .unwrap_or_default();
        let events = tracing::build(TraceInputs {
            pid,
            url,
            engine_events: trace.engine_events,
            profile: finishing.profile.flatten(),
            agent_events: finishing.agent_events,
            agent_anchor,
            network,
            start_us: trace.start_us.unwrap_or(0.0),
            end_us,
        });
        if trace.stream {
            let handle = format!("trace-{}", self.next_stream);
            self.next_stream += 1;
            self.streams.insert(handle.clone(), (tracing::file_text(&events), 0));
            out.push(event(
                "Tracing.tracingComplete",
                json!({"dataLossOccurred": trace.profile_failed, "stream": handle, "traceFormat": "json", "streamCompression": "none"}),
            ));
            return;
        }
        for chunk in events.chunks(2000) {
            out.push(event("Tracing.dataCollected", json!({"value": chunk})));
        }
        out.push(event("Tracing.tracingComplete", json!({"dataLossOccurred": trace.profile_failed})));
    }

    /// The session's network events, for the trace.
    fn note_network(&mut self, method: &str, params: &Value) {
        let Some(trace) = &mut self.trace else { return };
        let Some(request) = params["requestId"].as_str() else { return };
        let wall_us = |seconds: &Value| seconds.as_f64().map_or(0.0, |seconds| seconds * 1_000_000.0);
        match method {
            "Network.requestWillBeSent" => {
                trace.network.insert(
                    request.to_owned(),
                    NetworkRecord {
                        request_id: request.to_owned(),
                        url: params["request"]["url"].as_str().unwrap_or_default().to_owned(),
                        method: params["request"]["method"].as_str().unwrap_or("GET").to_owned(),
                        start_us: wall_us(&params["timestamp"]),
                        ..Default::default()
                    },
                );
            }
            "Network.responseReceived" => {
                if let Some(record) = trace.network.get_mut(request) {
                    record.response_us = Some(wall_us(&params["timestamp"]));
                    record.status = params["response"]["status"].as_i64();
                    record.mime_type = params["response"]["mimeType"].as_str().unwrap_or_default().to_owned();
                }
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                if let Some(record) = trace.network.get_mut(request) {
                    record.end_us = Some(wall_us(&params["timestamp"]));
                    record.encoded_length = params["encodedDataLength"].as_f64().unwrap_or(0.0);
                    record.failed = method == "Network.loadingFailed";
                }
            }
            _ => {}
        }
    }

    /// `Network.loadNetworkResource`: the frontend asks the page to fetch a file (a source map),
    /// since the frontend itself is another origin. The text is read with `IO.read`.
    async fn load_network_resource(&mut self, params: &Value, out: &mut Vec<String>) -> Result<Value, (i64, String)> {
        let Some(url) = params["url"].as_str() else { return fail("url is required") };
        let options = &params["options"];
        let request = json!({
            "url": url,
            "includeCredentials": options["includeCredentials"].as_bool().unwrap_or(false),
            "disableCache": options["disableCache"].as_bool().unwrap_or(false),
        });
        let fetched = self.agent_command("Aries.fetchText", &request, out).await;
        let Ok(fetched) = fetched else {
            return Ok(json!({"resource": {"success": false, "netError": -2, "netErrorName": "net::ERR_FAILED"}}));
        };
        let handle = format!("res-{}", self.next_stream);
        self.next_stream += 1;
        let text = fetched["text"].as_str().unwrap_or_default().to_owned();
        self.streams.insert(handle.clone(), (text, 0));
        Ok(json!({"resource": {
            "success": fetched["ok"].as_bool().unwrap_or(false),
            "httpStatusCode": fetched["status"],
            "headers": fetched["headers"],
            "stream": handle,
        }}))
    }

    /// `IO.read` on a trace stream.
    fn stream_read(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let Some(handle) = params["handle"].as_str() else { return fail("handle is required") };
        let Some((text, position)) = self.streams.get_mut(handle) else { return fail("Invalid stream handle") };
        let size = params["size"].as_u64().map_or(1 << 20, |size| size.clamp(1, 16 << 20) as usize);
        if let Some(offset) = params["offset"].as_u64() {
            *position = (offset as usize).min(text.len());
        }
        let mut end = (*position + size).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let data = text[*position..end].to_owned();
        *position = end;
        Ok(json!({"data": data, "eof": end >= text.len(), "base64Encoded": false}))
    }

    // ---- the end ------------------------------------------------------------------------

    async fn close(&mut self) {
        if self.attached {
            let (tab, name) = (self.tab, self.name.clone());
            let _ = self.blocking(move |delegate| delegate.inspector_detach(tab, &name)).await;
            self.attached = false;
        }
        if self.emulation.window_state() != "{}" {
            self.emulation = Emulation::default();
            let tab = self.tab;
            let _ = self.blocking(move |delegate| delegate.emulate(tab, "{}")).await;
        }
    }
}

/// The script that makes the agent run one command and hand back its events.
fn agent_call_script(method: &str, params: &Value) -> String {
    format!(
        "(async()=>{{const a=window.__ariesDT;if(!a)return {{missing:true}};\
         const r=await a.call({},{});return {{r,events:a.drain()}};}})()\n//# sourceURL=aries-devtools-call.js",
        Value::String(method.to_owned()),
        params
    )
}

/// Puts `id` into a stored command.
fn command_with_id(command: &str, id: i64) -> String {
    match serde_json::from_str::<Value>(command) {
        Ok(mut value) => {
            value["id"] = json!(id);
            value.to_string()
        }
        Err(_) => command.to_owned(),
    }
}

/// The delegate may hand back the value as JSON text.
fn normalize(value: Value) -> Value {
    match value {
        Value::String(text) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_objects_and_v8_objects_are_told_apart() {
        assert!(is_agent_object("o12"));
        assert!(!is_agent_object("o"));
        assert!(!is_agent_object("{\"injectedScriptId\":1,\"id\":3}"));
        assert_eq!(object_id_of(&json!({"promiseObjectId": "o3"})), Some("o3"));
    }

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn stored_commands_get_a_new_id() {
        let text = command_with_id(r#"{"id":4,"method":"Debugger.enable","params":{}}"#, -7);
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["id"], -7);
        assert_eq!(value["method"], "Debugger.enable");
    }

    #[test]
    fn agent_script_names_its_source() {
        let script = agent_call_script("DOM.getDocument", &json!({"depth": 1}));
        assert!(script.contains("DOM.getDocument") && script.ends_with("aries-devtools-call.js"));
    }
}
