//! Headless host: drives the pages of `aries-engine serve` over its CDP
//! endpoint (HTTP discovery plus one WebSocket per page).
//!
//! Only loopback addresses are accepted. The client sends no `Origin` header,
//! so the server's own request guard lets it in (see `docs/AUTOMATION.md`).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::host::{BoxFuture, BrowserHost, KeyPress, TabInfo};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_NETWORK_RECORDS: usize = 500;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// One WebSocket session on one page target.
struct Conn {
    out: mpsc::UnboundedSender<String>,
    pending: Pending,
    network: Arc<Mutex<Vec<Value>>>,
    next: AtomicU64,
}

impl Conn {
    async fn open(port: u16, id: &str) -> Result<Arc<Self>, String> {
        let url = format!("ws://127.0.0.1:{port}/devtools/page/{id}");
        let (socket, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| format!("cannot connect to page {id}: {e}"))?;
        let (mut sink, mut stream) = socket.split();
        let (out, mut outgoing) = mpsc::unbounded_channel::<String>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let network: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(async move {
            while let Some(text) = outgoing.recv().await {
                if sink.send(Message::text(text)).await.is_err() {
                    break;
                }
            }
        });
        let reader_pending = pending.clone();
        let reader_network = network.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else { continue };
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                let Some(id) = value.get("id").and_then(Value::as_u64) else {
                    record_network_event(&reader_network, &value);
                    continue;
                };
                let waiter = reader_pending.lock().remove(&id);
                if let Some(waiter) = waiter {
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
            }
            // Socket closed: fail everything still waiting.
            let waiting: Vec<_> = reader_pending.lock().drain().collect();
            for (_, waiter) in waiting {
                let _ = waiter.send(Err("the page connection closed".to_owned()));
            }
        });
        let conn = Arc::new(Self { out, pending, network, next: AtomicU64::new(1) });
        let _ = conn.call("Network.enable", json!({})).await;
        Ok(conn)
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        self.pending.lock().insert(id, reply);
        let message = json!({"id": id, "method": method, "params": params}).to_string();
        if self.out.send(message).is_err() {
            self.pending.lock().remove(&id);
            return Err("the page connection closed".to_owned());
        }
        match tokio::time::timeout(CALL_TIMEOUT, answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the page connection closed".to_owned()),
            Err(_) => {
                self.pending.lock().remove(&id);
                Err(format!("{method} timed out"))
            }
        }
    }
}

/// Host for `aries-engine serve` on this computer.
pub struct CdpHost {
    port: u16,
    conns: tokio::sync::Mutex<HashMap<String, Arc<Conn>>>,
    active: Mutex<Option<String>>,
}

impl CdpHost {
    /// `port` is the CDP port of a server on 127.0.0.1.
    pub fn new(port: u16) -> Self {
        Self { port, conns: tokio::sync::Mutex::new(HashMap::new()), active: Mutex::new(None) }
    }

    async fn http(&self, method: &str, path: &str) -> Result<String, String> {
        let mut stream = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::TcpStream::connect(("127.0.0.1", self.port)),
        )
        .await
        .map_err(|_| "the engine did not answer".to_owned())?
        .map_err(|e| format!("cannot reach the engine on port {}: {e}", self.port))?;
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            self.port
        );
        stream.write_all(request.as_bytes()).await.map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        tokio::time::timeout(Duration::from_secs(15), stream.read_to_end(&mut raw))
            .await
            .map_err(|_| "the engine did not finish its answer".to_owned())?
            .map_err(|e| e.to_string())?;
        parse_http_response(&raw)
    }

    async fn conn(&self, tab: &str) -> Result<Arc<Conn>, String> {
        let mut conns = self.conns.lock().await;
        if let Some(conn) = conns.get(tab) {
            return Ok(conn.clone());
        }
        let conn = Conn::open(self.port, tab).await?;
        // Start console and network capture with every new document. Best effort.
        let _ = conn
            .call("Page.addScriptToEvaluateOnNewDocument", json!({"source": crate::scripts::install_script()}))
            .await;
        conns.insert(tab.to_owned(), conn.clone());
        Ok(conn)
    }
}

/// Splits an HTTP/1.1 response and returns the body of a 2xx answer.
fn parse_http_response(raw: &[u8]) -> Result<String, String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "the engine sent a broken answer".to_owned())?;
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let body = &raw[split + 4..];
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        return Err(format!("the engine answered HTTP {status}"));
    }
    let body = if head.contains("transfer-encoding: chunked") { dechunk(body) } else { body.to_vec() };
    Ok(String::from_utf8_lossy(&body).into_owned())
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = data.windows(2).position(|w| w == b"\r\n") else { break };
        let size_text = String::from_utf8_lossy(&data[..line_end]).into_owned();
        let size_text = size_text.split(';').next().unwrap_or("").trim().to_owned();
        let Ok(size) = usize::from_str_radix(&size_text, 16) else { break };
        data = &data[line_end + 2..];
        if size == 0 || data.len() < size {
            if size > 0 {
                out.extend_from_slice(data);
            }
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

fn tab_from_json(value: &Value, active: &Option<String>, first: bool) -> Option<TabInfo> {
    if value.get("type").and_then(Value::as_str).is_some_and(|t| t != "page") {
        return None;
    }
    let id = value.get("id").and_then(Value::as_str)?.to_owned();
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    let is_active = match active {
        Some(a) => *a == id,
        None => first,
    };
    Some(TabInfo { id, url: text("url"), title: text("title"), active: is_active })
}

/// Windows virtual key code for keys that have no text.
fn virtual_key_code(key: &str) -> u32 {
    match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Escape" => 27,
        " " => 32,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Delete" => 46,
        other => {
            let mut chars = other.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => c.to_ascii_uppercase() as u32,
                _ => 0,
            }
        }
    }
}

/// CDP modifier bit mask: Alt 1, Ctrl 2, Meta 4, Shift 8.
fn modifier_mask(key: &KeyPress) -> u32 {
    (key.alt as u32) | ((key.control as u32) << 1) | ((key.meta as u32) << 2) | ((key.shift as u32) << 3)
}

impl BrowserHost for CdpHost {
    fn kind(&self) -> &'static str {
        "headless"
    }

    fn tabs(&self) -> BoxFuture<'_, Result<Vec<TabInfo>, String>> {
        Box::pin(async move {
            let body = self.http("GET", "/json/list").await?;
            let list: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
            let active = self.active.lock().clone();
            let mut tabs: Vec<TabInfo> = Vec::new();
            for item in list.as_array().cloned().unwrap_or_default() {
                if let Some(tab) = tab_from_json(&item, &active, tabs.is_empty()) {
                    tabs.push(tab);
                }
            }
            // The remembered active tab may be gone; fall back to the first.
            if !tabs.is_empty() && !tabs.iter().any(|t| t.active) {
                tabs[0].active = true;
            }
            Ok(tabs)
        })
    }

    fn new_tab(&self, url: Option<String>) -> BoxFuture<'_, Result<TabInfo, String>> {
        Box::pin(async move {
            let path = match url {
                Some(url) => format!("/json/new?{}", url::form_urlencoded::byte_serialize(url.as_bytes()).collect::<String>()),
                None => "/json/new".to_owned(),
            };
            let body = self.http("PUT", &path).await?;
            let value: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
            let tab = tab_from_json(&value, &None, false).ok_or("the engine did not describe the new tab")?;
            Ok(tab)
        })
    }

    fn close_tab(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.conns.lock().await.remove(&tab);
            self.http("GET", &format!("/json/close/{tab}")).await?;
            let mut active = self.active.lock();
            if active.as_deref() == Some(tab.as_str()) {
                *active = None;
            }
            Ok(())
        })
    }

    fn activate(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.http("GET", &format!("/json/activate/{tab}")).await?;
            *self.active.lock() = Some(tab);
            Ok(())
        })
    }

    fn navigate(&self, tab: String, url: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let conn = self.conn(&tab).await?;
            let result = conn.call("Page.navigate", json!({"url": url})).await?;
            if let Some(error) = result.get("errorText").and_then(Value::as_str) {
                return Err(format!("navigation failed: {error}"));
            }
            Ok(())
        })
    }

    fn reload(&self, tab: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.conn(&tab).await?.call("Page.reload", json!({})).await.map(|_| ())
        })
    }

    fn evaluate(&self, tab: String, script: String) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let conn = self.conn(&tab).await?;
            let result = conn
                .call(
                    "Runtime.evaluate",
                    json!({"expression": script, "returnByValue": true, "awaitPromise": true}),
                )
                .await?;
            if let Some(details) = result.get("exceptionDetails") {
                let text = details
                    .pointer("/exception/description")
                    .or_else(|| details.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("the script threw an error");
                return Err(text.to_owned());
            }
            Ok(result.pointer("/result/value").cloned().unwrap_or(Value::Null))
        })
    }

    fn screenshot(&self, tab: String, full_page: bool) -> BoxFuture<'_, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let conn = self.conn(&tab).await?;
            let result = conn
                .call(
                    "Page.captureScreenshot",
                    json!({"format": "png", "captureBeyondViewport": full_page}),
                )
                .await
                .map_err(|e| format!("{e} (screenshots need real layout: start with --lazy, the default of `aries-engine mcp`)"))?;
            let data = result.get("data").and_then(Value::as_str).ok_or("the engine returned no image")?;
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|e| format!("bad image data: {e}"))
        })
    }

    fn press_key(
        &self,
        tab: String,
        key: KeyPress,
        target: Value,
    ) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let has_target = target.get("ref").is_some() || target.get("selector").is_some();
            if has_target {
                let answer = self.evaluate(tab.clone(), crate::scripts::focus_script(&target)).await?;
                if answer.get("error").is_some() {
                    return Ok(answer);
                }
            }
            let conn = self.conn(&tab).await?;
            let modifiers = modifier_mask(&key);
            let code = virtual_key_code(&key.key);
            let single = key.key.chars().count() == 1;
            let text = if single {
                Some(key.key.clone())
            } else if key.key == "Enter" {
                Some("\r".to_owned())
            } else {
                None
            };
            let typed = text.is_some() && !key.control && !key.meta;
            let mut down = json!({
                "type": if typed { "keyDown" } else { "rawKeyDown" },
                "key": key.key, "modifiers": modifiers,
                "windowsVirtualKeyCode": code, "nativeVirtualKeyCode": code,
            });
            if typed {
                down["text"] = json!(text);
            }
            let sent = conn.call("Input.dispatchKeyEvent", down).await;
            if sent.is_err() {
                // The server does not do real key input: use DOM events.
                return self
                    .evaluate(tab, crate::scripts::press_key_script(&key, Some(&target)))
                    .await;
            }
            conn.call(
                "Input.dispatchKeyEvent",
                json!({"type": "keyUp", "key": key.key, "modifiers": modifiers,
                       "windowsVirtualKeyCode": code, "nativeVirtualKeyCode": code}),
            )
            .await?;
            Ok(json!({"ok": true, "key": key.key, "input": "real key events"}))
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
            let conn = self.conn(&tab).await?;
            Ok(Some(filter_network_events(
                &conn.network,
                url_contains.as_deref(),
                limit,
                clear,
            )))
        })
    }

    fn network_response_body(
        &self,
        tab: String,
        request_id: String,
    ) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let conn = self.conn(&tab).await?;
            let result = conn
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

/// Filters and optionally clears a recorded CDP `Network.*` buffer.
pub fn filter_network_events(
    network: &Arc<Mutex<Vec<Value>>>,
    url_contains: Option<&str>,
    limit: usize,
    clear: bool,
) -> Value {
    let mut list = network.lock();
    let mut filtered: Vec<Value> = list
        .iter()
        .filter(|entry| {
            url_contains.is_none_or(|needle| {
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
    json!({
        "source": "cdp",
        "total": total,
        "requests": filtered,
    })
}

/// Records a CDP `Network.*` event JSON object into a bounded ring buffer.
pub fn record_network_event(network: &Arc<Mutex<Vec<Value>>>, event: &Value) {
    let Some(method) = event.get("method").and_then(Value::as_str) else { return };
    let Some(params) = event.get("params") else { return };
    let Some(request_id) = params.get("requestId").and_then(Value::as_str) else { return };
    let mut list = network.lock();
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
            if list.len() > MAX_NETWORK_RECORDS {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_response_body_is_returned_for_2xx_only() {
        let ok = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]";
        assert_eq!(parse_http_response(ok).unwrap(), "[]");
        let bad = b"HTTP/1.1 403 Forbidden\r\n\r\nno";
        assert!(parse_http_response(bad).unwrap_err().contains("403"));
        assert!(parse_http_response(b"garbage").is_err());
    }

    #[test]
    fn chunked_bodies_are_decoded() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(parse_http_response(raw).unwrap(), "hello world");
    }

    #[test]
    fn tabs_skip_non_pages_and_mark_the_active_one() {
        let page = json!({"id": "A", "type": "page", "url": "https://a.test/", "title": "A"});
        let worker = json!({"id": "W", "type": "service_worker"});
        assert!(tab_from_json(&worker, &None, true).is_none());
        assert!(tab_from_json(&page, &None, true).unwrap().active);
        assert!(!tab_from_json(&page, &Some("B".into()), true).unwrap().active);
        assert!(tab_from_json(&page, &Some("A".into()), false).unwrap().active);
    }

    #[test]
    fn key_codes_and_modifiers() {
        assert_eq!(virtual_key_code("Enter"), 13);
        assert_eq!(virtual_key_code("a"), 65);
        assert_eq!(virtual_key_code("F13"), 0);
        let key = KeyPress { key: "a".into(), control: true, shift: true, alt: false, meta: false };
        assert_eq!(modifier_mask(&key), 2 | 8);
    }
}
