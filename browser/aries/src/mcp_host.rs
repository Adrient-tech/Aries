//! The window's side of the Aries MCP server (`agent/aries-mcp`).
//!
//! Off by default. Turn it on with the setting `ai.mcp_server` (Settings), or
//! for one run with `aries --mcp-server [--mcp-port PORT]`. The server then
//! listens on 127.0.0.1 only, prints a bearer token on standard error and
//! stores it in `<config dir>/mcp/token` (owner access only).
//!
//! The server drives the live tabs of this window through the same channel
//! the AI panel uses (`ai_backend::PageOp`, here `PageOp::Mcp`). Questions
//! about logins, payments, downloads and form sends appear in the AI panel
//! with Allow, Always allow and Deny. Audit lines go to the panel's Activity
//! view.
//!
//! The `screenshot` tool takes a PNG of the page through `TabCommand::Capture`
//! (works for pages in this process and in renderer processes).

// Aries' lint config prefers parking_lot, which this crate does not depend on.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use aries_mcp::{
    ApprovalRequest, Approver, AuditSink, BrowserHost, Decision, McpOptions, TabInfo,
    host::BoxFuture,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::ai_backend::{self, McpOp};

/// How long the window may take to answer one request.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a person may take to answer a question.
const QUESTION_TIMEOUT: Duration = Duration::from_secs(300);

fn tab_number(tab: &str) -> Result<u64, String> {
    tab.parse::<u64>().map_err(|_| format!("bad tab id: {tab}"))
}

async fn answer<T>(receiver: oneshot::Receiver<T>) -> Result<T, String> {
    match tokio::time::timeout(ANSWER_TIMEOUT, receiver).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_)) => Err("the window did not answer (the tab may have closed)".to_owned()),
        Err(_) => Err("the window took too long to answer".to_owned()),
    }
}

/// Live tabs of the window, through `PageOp::Mcp`.
pub struct WindowHost {
    net_sessions: tokio::sync::Mutex<HashMap<u64, Arc<WindowNetSession>>>,
}

struct WindowNetSession {
    name: String,
    network: Arc<Mutex<Vec<Value>>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    next_id: AtomicU64,
}

impl WindowHost {
    pub fn new() -> Self {
        Self { net_sessions: tokio::sync::Mutex::new(HashMap::new()) }
    }

    async fn net_session(&self, tab_id: u64) -> Result<Arc<WindowNetSession>, String> {
        let mut guard = self.net_sessions.lock().await;
        if let Some(existing) = guard.get(&tab_id) {
            return Ok(Arc::clone(existing));
        }
        let name = format!("mcp-net-{tab_id}");
        let network: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let sink_net = Arc::clone(&network);
        let sink_pending = Arc::clone(&pending);
        let sink: crate::host_inspector::Sink = Arc::new(move |text| {
            let Ok(value) = serde_json::from_str::<Value>(&text) else { return };
            if let Some(id) = value.get("id").and_then(Value::as_u64) {
                if let Some(waiter) = sink_pending.lock().ok().and_then(|mut map| map.remove(&id)) {
                    let answer = match value.get("error") {
                        Some(error) => Err(error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("protocol error")
                            .to_owned()),
                        None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let _ = waiter.send(answer);
                }
            } else {
                record_window_network_event(&sink_net, &value);
            }
        });
        let (reply, receiver) = oneshot::channel();
        ai_backend::send_mcp_op(McpOp::InspectorAttach { tab: tab_id, session: name.clone(), sink, reply })?;
        answer(receiver).await??;
        let session = Arc::new(WindowNetSession {
            name,
            network,
            pending,
            next_id: AtomicU64::new(1),
        });
        let _ = session.call("Network.enable", json!({})).await;
        guard.insert(tab_id, Arc::clone(&session));
        Ok(session)
    }
}

impl WindowNetSession {
    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(id, tx);
        }
        let msg = json!({"id": id, "method": method, "params": params}).to_string();
        if let Err(err) = crate::host_inspector::dispatch(&self.name, msg) {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(err);
        }
        answer(rx).await?
    }
}

fn record_window_network_event(network: &Arc<Mutex<Vec<Value>>>, event: &Value) {
    let Some(method) = event.get("method").and_then(Value::as_str) else { return };
    let Some(params) = event.get("params") else { return };
    let Some(request_id) = params.get("requestId").and_then(Value::as_str) else { return };
    let Ok(mut list) = network.lock() else { return };
    match method {
        "Network.requestWillBeSent" => {
            let req = params.get("request");
            list.push(json!({
                "kind": "cdp",
                "request_id": request_id,
                "url": req.and_then(|r| r.get("url")).cloned().unwrap_or(Value::Null),
                "method": req.and_then(|r| r.get("method")).cloned().unwrap_or(Value::Null),
                "request_headers": req.and_then(|r| r.get("headers")).cloned().unwrap_or(Value::Null),
                "type": params.get("type").cloned().unwrap_or(Value::Null),
                "timestamp": params.get("timestamp").cloned().unwrap_or(Value::Null),
            }));
            if list.len() > 500 {
                list.remove(0);
            }
        }
        "Network.responseReceived" => {
            let resp = params.get("response");
            if let Some(entry) = list.iter_mut().rev().find(|e| e.get("request_id").and_then(Value::as_str) == Some(request_id)) {
                entry["status"] = resp.and_then(|r| r.get("status")).cloned().unwrap_or(Value::Null);
                entry["status_text"] = resp.and_then(|r| r.get("statusText")).cloned().unwrap_or(Value::Null);
                entry["mime_type"] = resp.and_then(|r| r.get("mimeType")).cloned().unwrap_or(Value::Null);
                entry["response_headers"] = resp.and_then(|r| r.get("headers")).cloned().unwrap_or(Value::Null);
                if let Some(ty) = params.get("type") {
                    entry["type"] = ty.clone();
                }
            }
        }
        "Network.loadingFinished" => {
            if let Some(entry) = list.iter_mut().rev().find(|e| e.get("request_id").and_then(Value::as_str) == Some(request_id)) {
                entry["finished"] = json!(true);
                entry["encoded_data_length"] = params.get("encodedDataLength").cloned().unwrap_or(Value::Null);
            }
        }
        "Network.loadingFailed" => {
            if let Some(entry) = list.iter_mut().rev().find(|e| e.get("request_id").and_then(Value::as_str) == Some(request_id)) {
                entry["failed"] = json!(true);
                entry["error"] = params.get("errorText").cloned().unwrap_or(Value::Null);
            }
        }
        _ => {}
    }
}

impl BrowserHost for WindowHost {
    fn kind(&self) -> &'static str {
        "window"
    }

    fn tabs(&self) -> BoxFuture<'_, Result<Vec<TabInfo>, String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::Tabs { reply })?;
            let tabs = answer(receiver).await?;
            Ok(tabs
                .into_iter()
                .map(|t| TabInfo { id: t.id.to_string(), url: t.url, title: t.title, active: t.active })
                .collect())
        })
    }

    fn new_tab(&self, url: Option<String>) -> BoxFuture<'_, Result<TabInfo, String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::NewTab { url: url.clone(), reply })?;
            let id = answer(receiver).await?.ok_or("the window could not open a tab")?;
            Ok(TabInfo {
                id: id.to_string(),
                url: url.unwrap_or_else(|| "about:blank".to_owned()),
                title: String::new(),
                active: true,
            })
        })
    }

    fn close_tab(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::CloseTab { tab: tab_number(&tab)?, reply })?;
            answer(receiver).await?.then_some(()).ok_or_else(|| "no such tab".to_owned())
        })
    }

    fn activate(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::Activate { tab: tab_number(&tab)?, reply })?;
            answer(receiver).await?.then_some(()).ok_or_else(|| "no such tab".to_owned())
        })
    }

    fn navigate(&self, tab: String, url: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::Navigate { tab: tab_number(&tab)?, url, reply })?;
            answer(receiver).await?.then_some(()).ok_or_else(|| "no such tab".to_owned())
        })
    }

    fn reload(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::Reload { tab: tab_number(&tab)?, reply })?;
            answer(receiver).await?.then_some(()).ok_or_else(|| "no such tab".to_owned())
        })
    }

    fn history_go(&self, tab: String, delta: i32) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::History { tab: tab_number(&tab)?, delta: i64::from(delta), reply })?;
            answer(receiver).await?.then_some(()).ok_or_else(|| "no such tab".to_owned())
        })
    }

    fn evaluate(&self, tab: String, script: String) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::Evaluate { tab: tab_number(&tab)?, script, reply })?;
            answer(receiver).await?
        })
    }

    fn screenshot(&self, tab: String, full_page: bool) -> BoxFuture<'_, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let (reply, receiver) = oneshot::channel();
            ai_backend::send_mcp_op(McpOp::Capture { tab: tab_number(&tab)?, full_page, reply })?;
            // A full-page capture of a long page may take up to 30 s in the host.
            match tokio::time::timeout(ANSWER_TIMEOUT + Duration::from_secs(5), receiver).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err("the window did not answer (the tab may have closed)".to_owned()),
                Err(_) => Err("the screenshot took too long".to_owned()),
            }
        })
    }

    fn network_events(
        &self,
        tab: String,
        url_contains: Option<String>,
        limit: usize,
        clear: bool,
    ) -> BoxFuture<'_, Result<Option<Value>, String>> {
        Box::pin(async move {
            let tab_id = tab_number(&tab)?;
            let session = self.net_session(tab_id).await?;
            let Ok(mut list) = session.network.lock() else {
                return Ok(None);
            };
            let mut filtered: Vec<Value> = list
                .iter()
                .filter(|entry| {
                    url_contains.as_deref().is_none_or(|needle| {
                        entry
                            .get("url")
                            .and_then(Value::as_str)
                            .is_some_and(|url| url.contains(needle))
                    })
                })
                .cloned()
                .collect();
            let total = filtered.len();
            if filtered.len() > limit {
                filtered.drain(..filtered.len() - limit);
            }
            if clear {
                list.clear();
            }
            Ok(Some(json!({
                "source": "cdp",
                "total": total,
                "requests": filtered,
            })))
        })
    }

    fn network_response_body(
        &self,
        tab: String,
        request_id: String,
    ) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let tab_id = tab_number(&tab)?;
            let session = self.net_session(tab_id).await?;
            let result = session
                .call("Network.getResponseBody", json!({ "requestId": request_id }))
                .await?;
            Ok(json!({
                "request_id": request_id,
                "body": result.get("body").cloned().unwrap_or(Value::Null),
                "base64_encoded": result.get("base64Encoded").and_then(Value::as_bool).unwrap_or(false),
            }))
        })
    }
}

/// Asks in the AI panel. Panel auto mode ("Always allow") answers at once,
/// like it does for the chat agent.
struct PanelApprover;

impl Approver for PanelApprover {
    fn ask(&self, request: ApprovalRequest) -> BoxFuture<'_, Decision> {
        Box::pin(async move {
            if crate::settings::get().ai_auto_approve {
                return Decision::Allow;
            }
            let (approval, receiver) = crate::ai_panel::Approval::new();
            if ai_backend::send_mcp_op(McpOp::Ask { description: request.description, approval }).is_err() {
                return Decision::Deny;
            }
            match tokio::time::timeout(QUESTION_TIMEOUT, receiver).await {
                Ok(Ok(true)) => Decision::Allow,
                _ => Decision::Deny,
            }
        })
    }
}

/// Audit lines go to the AI panel's log, so its Activity view shows them.
struct PanelAudit;

impl AuditSink for PanelAudit {
    fn record(&self, kind: &str, tool: &str, detail: &str, outcome: &str) {
        if let Some(ai) = ai_backend::ai() {
            ai.audit().record(kind, &format!("mcp.{tool}"), detail, outcome);
        }
    }
}

/// Starts the MCP endpoint when the setting or `--mcp-server` asks for it.
/// Returns without starting anything otherwise.
pub fn start_if_enabled(cli_enabled: bool, cli_port: Option<u16>) {
    let settings = crate::settings::get();
    if !(cli_enabled || settings.mcp_server) {
        return;
    }
    let port = cli_port.unwrap_or(settings.mcp_port);
    let options = McpOptions {
        profile_dir: Some(crate::settings::config_dir()),
        ..Default::default()
    };
    let approver: Arc<dyn Approver> = Arc::new(PanelApprover);
    let audit: Arc<dyn AuditSink> = Arc::new(PanelAudit);
    let engine = match options.engine(Arc::new(WindowHost::new()), Some(approver), Some(audit)) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("Aries MCP server not started: {error}");
            return;
        }
    };
    match aries_mcp::spawn_http_thread(engine, options, port) {
        Ok(info) => eprintln!("{}", info.banner()),
        Err(error) => eprintln!("Aries MCP server not started: {error}"),
    }
}
