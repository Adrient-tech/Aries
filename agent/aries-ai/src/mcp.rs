// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A small MCP (Model Context Protocol) client: stdio and HTTP servers,
//! tool listing and tool calls. Tools of enabled servers are offered to the
//! model as `mcp__<server>__<tool>`; every call goes through the tool policy
//! and the audit log (see `lib.rs`).
//!
//! Role matches the upstream UI's `mcp` crate (MPL-2.0): the person adds
//! servers, Aries checks them and lists their tools. the upstream UI's OAuth sign-in
//! and tool-schema caching are not ported; HTTP servers take an optional
//! bearer token. Only JSON-RPC 2.0 over newline-delimited stdio and over
//! "streamable HTTP" (JSON or event-stream replies) is spoken.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use aries_ai_transport::{CancelFlag, CurlClient, HttpRequest, Method};
use parking_lot::Mutex;
use serde_json::{Value, json};

const PROTOCOL_VERSION: &str = "2025-03-26";
const SETUP_TIMEOUT: Duration = Duration::from_secs(20);
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// Largest tool result handed back (characters).
pub const MAX_RESULT_CHARS: usize = 8_000;

/// How to reach one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpTransport {
    /// A program that speaks MCP on stdin/stdout.
    Stdio { command: String, args: Vec<String>, env: Vec<(String, String)> },
    /// A server at an `https://` (or loopback `http://`) address.
    Http { url: String, bearer: Option<String> },
}

/// One configured server. Holds secrets only while connecting; the browser
/// keeps them in the credential store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    /// Lowercase letters, digits and dashes; namespaces the tools.
    pub id: String,
    /// Name shown to the person.
    pub name: String,
    /// How to connect.
    pub transport: McpTransport,
    /// Disabled servers are kept but never started.
    pub enabled: bool,
}

/// A tool a server offers.
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    /// The server's own name for the tool.
    pub name: String,
    /// Description for the model.
    pub description: String,
    /// JSON Schema of the arguments.
    pub schema: Value,
    /// The server says the tool only reads.
    pub read_only: bool,
}

/// Why a server could not be used, in the words of the upstream UI's check result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpFault {
    /// The program was not found or could not start.
    NotFound,
    /// It did not answer in time.
    Timeout,
    /// It wants a sign-in Aries cannot do (HTTP 401/403).
    SignIn,
    /// It answered outside the protocol or closed.
    Failed,
}

/// Result of checking a server.
#[derive(Debug, Clone, PartialEq)]
pub struct McpCheck {
    /// The name the server gives itself.
    pub server_name: Option<String>,
    /// Its tools.
    pub tools: Vec<McpTool>,
}

/// The tool name the model sees.
pub fn model_tool_name(server: &str, tool: &str) -> String {
    let clean: String = tool
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let name = format!("mcp__{server}__{clean}");
    name.chars().take(64).collect()
}

fn result_of(reply: &Value) -> Result<Value, String> {
    if let Some(error) = reply.get("error") {
        let message = error.get("message").and_then(Value::as_str).unwrap_or("the server reported an error");
        return Err(message.chars().take(300).collect());
    }
    Ok(reply.get("result").cloned().unwrap_or(Value::Null))
}

fn tools_of(result: &Value) -> Vec<McpTool> {
    result
        .get("tools")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|tool| {
                    let name = tool.get("name")?.as_str()?.to_owned();
                    Some(McpTool {
                        description: tool
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .chars()
                            .take(600)
                            .collect(),
                        schema: tool.get("inputSchema").cloned().unwrap_or_else(|| json!({"type": "object"})),
                        read_only: tool
                            .pointer("/annotations/readOnlyHint")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        name,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn text_of(result: &Value) -> Result<String, String> {
    let mut out = String::new();
    if let Some(parts) = result.get("content").and_then(Value::as_array) {
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("text") => {
                    out.push_str(part.get("text").and_then(Value::as_str).unwrap_or(""));
                    out.push('\n');
                }
                Some(other) => out.push_str(&format!("[{other} content omitted]\n")),
                None => {}
            }
        }
    }
    if out.is_empty() {
        out = result.to_string();
    }
    let out: String = out.trim().chars().take(MAX_RESULT_CHARS).collect();
    if result.get("isError").and_then(Value::as_bool).unwrap_or(false) { Err(out) } else { Ok(out) }
}

// ---------------------------------------------------------------- stdio

struct StdioSession {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    lines: Mutex<Receiver<String>>,
    next: AtomicU64,
}

impl Drop for StdioSession {
    fn drop(&mut self) {
        let _ = self.child.lock().kill();
        let _ = self.child.lock().wait();
    }
}

impl StdioSession {
    fn start(command: &str, args: &[String], env: &[(String, String)]) -> Result<Self, McpFault> {
        let mut child = Command::new(command)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| McpFault::NotFound)?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            return Err(McpFault::Failed);
        };
        let (sender, lines) = channel();
        std::thread::Builder::new()
            .name("aries-mcp-read".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| McpFault::Failed)?;
        Ok(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            lines: Mutex::new(lines),
            next: AtomicU64::new(1),
        })
    }

    fn send(&self, message: &Value) -> Result<(), McpFault> {
        let mut stdin = self.stdin.lock();
        writeln!(stdin, "{message}").map_err(|_| McpFault::Failed)?;
        stdin.flush().map_err(|_| McpFault::Failed)
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpFault> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        // One request at a time: hold the reader while waiting.
        let lines = self.lines.lock();
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match lines.recv_timeout(left) {
                Ok(line) => {
                    let Ok(reply) = serde_json::from_str::<Value>(&line) else { continue };
                    if reply.get("id").and_then(Value::as_u64) == Some(id) && reply.get("method").is_none() {
                        return result_of(&reply).map_err(|_| McpFault::Failed);
                    }
                    // Notifications and server-initiated requests are ignored.
                }
                Err(RecvTimeoutError::Timeout) => return Err(McpFault::Timeout),
                Err(RecvTimeoutError::Disconnected) => return Err(McpFault::Failed),
            }
        }
    }
}

// ----------------------------------------------------------------- http

struct HttpSession {
    client: CurlClient,
    url: String,
    bearer: Option<String>,
    session_id: Mutex<Option<String>>,
    next: AtomicU64,
}

impl HttpSession {
    async fn post(&self, message: Value, timeout: Duration) -> Result<(u32, Vec<u8>), McpFault> {
        let mut headers = vec![
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("Accept".to_owned(), "application/json, text/event-stream".to_owned()),
            ("MCP-Protocol-Version".to_owned(), PROTOCOL_VERSION.to_owned()),
        ];
        if let Some(token) = &self.bearer {
            headers.push(("Authorization".into(), format!("Bearer {token}")));
        }
        if let Some(id) = self.session_id.lock().clone() {
            headers.push(("Mcp-Session-Id".into(), id));
        }
        let request = HttpRequest {
            method: Method::Post,
            url: self.url.clone(),
            headers,
            body: Some(message.to_string().into_bytes()),
            timeout,
        };
        let response = self.client.send(request, CancelFlag::new()).await.map_err(|_| McpFault::Failed)?;
        if let Some((_, id)) = response.headers.iter().find(|(name, _)| name == "mcp-session-id") {
            *self.session_id.lock() = Some(id.clone());
        }
        match response.status {
            401 | 403 => Err(McpFault::SignIn),
            200..=299 => Ok((response.status, response.body)),
            _ => Err(McpFault::Failed),
        }
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpFault> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (_, body) = self
            .post(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}), timeout)
            .await?;
        let text = String::from_utf8_lossy(&body);
        // A plain JSON reply, or an event stream whose `data:` lines hold it.
        let candidates = std::iter::once(text.trim().to_owned()).chain(
            text.lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|data| data.trim().to_owned()),
        );
        for candidate in candidates {
            if let Ok(reply) = serde_json::from_str::<Value>(&candidate) {
                if reply.get("id").and_then(Value::as_u64) == Some(id) {
                    return result_of(&reply).map_err(|_| McpFault::Failed);
                }
            }
        }
        Err(McpFault::Failed)
    }

    async fn notify(&self, method: &str) {
        let _ = self
            .post(json!({"jsonrpc": "2.0", "method": method}), SETUP_TIMEOUT)
            .await;
    }
}

// ------------------------------------------------------------- sessions

#[derive(Clone)]
enum Session {
    Stdio(Arc<StdioSession>),
    Http(Arc<HttpSession>),
}

impl Session {
    async fn request(&self, method: &'static str, params: Value, timeout: Duration) -> Result<Value, McpFault> {
        match self {
            Self::Stdio(session) => {
                let session = session.clone();
                tokio::task::spawn_blocking(move || session.request(method, params, timeout))
                    .await
                    .map_err(|_| McpFault::Failed)?
            }
            Self::Http(session) => session.request(method, params, timeout).await,
        }
    }

    async fn open(server: &McpServer) -> Result<(Self, Option<String>), McpFault> {
        let session = match &server.transport {
            McpTransport::Stdio { command, args, env } => {
                let (command, args, env) = (command.clone(), args.clone(), env.clone());
                let started = tokio::task::spawn_blocking(move || StdioSession::start(&command, &args, &env))
                    .await
                    .map_err(|_| McpFault::Failed)??;
                Self::Stdio(Arc::new(started))
            }
            McpTransport::Http { url, bearer } => {
                aries_ai_catalog::validate_base_url(url).map_err(|_| McpFault::Failed)?;
                Self::Http(Arc::new(HttpSession {
                    client: CurlClient::new(),
                    url: url.clone(),
                    bearer: bearer.clone(),
                    session_id: Mutex::new(None),
                    next: AtomicU64::new(1),
                }))
            }
        };
        let init = session
            .request(
                "initialize",
                json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {},
                    "clientInfo": {"name": "aries", "version": env!("CARGO_PKG_VERSION")}}),
                SETUP_TIMEOUT,
            )
            .await?;
        let name = init.pointer("/serverInfo/name").and_then(Value::as_str).map(str::to_owned);
        match &session {
            Self::Stdio(inner) => {
                let _ = inner.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
            }
            Self::Http(inner) => inner.notify("notifications/initialized").await,
        }
        Ok((session, name))
    }

    async fn list_tools(&self) -> Result<Vec<McpTool>, McpFault> {
        let result = self.request("tools/list", json!({}), SETUP_TIMEOUT).await?;
        Ok(tools_of(&result))
    }
}

/// Live server sessions, started the first time a tool is needed.
#[derive(Default)]
pub struct McpHub {
    sessions: tokio::sync::Mutex<HashMap<String, (Session, Vec<McpTool>)>>,
}

impl McpHub {
    /// Connects, lists the tools and disconnects. Used by "Check" in Settings.
    pub async fn check(&self, server: &McpServer) -> Result<McpCheck, McpFault> {
        let (session, name) = Session::open(server).await?;
        let tools = session.list_tools().await?;
        Ok(McpCheck { server_name: name, tools })
    }

    /// Drops the live session of a server (after it was edited or removed).
    pub async fn forget(&self, id: &str) {
        self.sessions.lock().await.remove(id);
    }

    /// Tools of every enabled server, starting sessions as needed. Servers
    /// that fail to start are skipped.
    pub async fn tools(&self, servers: &[McpServer]) -> Vec<(String, McpTool)> {
        let mut out = Vec::new();
        for server in servers.iter().filter(|s| s.enabled) {
            let cached = self.sessions.lock().await.get(&server.id).map(|(_, tools)| tools.clone());
            let tools = match cached {
                Some(tools) => tools,
                None => {
                    let Ok((session, _)) = Session::open(server).await else { continue };
                    let Ok(tools) = session.list_tools().await else { continue };
                    self.sessions.lock().await.insert(server.id.clone(), (session, tools.clone()));
                    tools
                }
            };
            out.extend(tools.into_iter().map(|tool| (server.id.clone(), tool)));
        }
        out
    }

    /// Calls one tool. `Err` carries text safe to show the model.
    pub async fn call(&self, server_id: &str, tool: &str, arguments: Value) -> Result<String, String> {
        let session = self
            .sessions
            .lock()
            .await
            .get(server_id)
            .map(|(session, _)| session.clone())
            .ok_or_else(|| "that server is not connected".to_owned())?;
        let result = session
            .request("tools/call", json!({"name": tool, "arguments": arguments}), CALL_TIMEOUT)
            .await
            .map_err(|fault| match fault {
                McpFault::Timeout => "the tool timed out".to_owned(),
                McpFault::SignIn => "the server refused access".to_owned(),
                _ => "the tool call failed".to_owned(),
            });
        match result {
            Ok(result) => text_of(&result),
            Err(error) => {
                // A broken session is dropped so the next call starts a fresh one.
                self.sessions.lock().await.remove(server_id);
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_model_safe() {
        assert_eq!(model_tool_name("linear", "list issues"), "mcp__linear__list_issues");
    }

    #[test]
    fn reads_tool_list_and_text() {
        let result = json!({"tools": [{"name": "a", "description": "d", "annotations": {"readOnlyHint": true}}]});
        let tools = tools_of(&result);
        assert_eq!(tools.len(), 1);
        assert!(tools[0].read_only);
        let reply = json!({"content": [{"type": "text", "text": "hi"}]});
        assert_eq!(text_of(&reply).unwrap(), "hi");
        assert!(text_of(&json!({"content": [{"type": "text", "text": "no"}], "isError": true})).is_err());
    }
}
