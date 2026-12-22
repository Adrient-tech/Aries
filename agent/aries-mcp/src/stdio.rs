//! MCP over standard input and output: one JSON message per line.
//!
//! Nothing but protocol messages may be written to standard output. Logs go
//! to standard error.
//!
//! When the client says it can answer `elicitation/create`, approval
//! questions are sent to it, so a person using the client sees Allow,
//! Always allow and Deny. Without that, sensitive actions need `--yes` or a
//! policy rule.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::safety::{ApprovalRequest, Approver, BoxFuture, Decision};
use crate::server::{McpEngine, Session, code, error_response};

/// Longest line accepted from the client.
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
const ELICIT_TIMEOUT: Duration = Duration::from_secs(300);

/// Sends requests to the client and waits for the answers.
struct Outbound {
    tx: mpsc::UnboundedSender<String>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    next: AtomicI64,
}

struct ElicitApprover {
    out: Arc<Outbound>,
}

impl Approver for ElicitApprover {
    fn ask(&self, request: ApprovalRequest) -> BoxFuture<'_, Decision> {
        Box::pin(async move {
            let id = self.out.next.fetch_add(1, Ordering::Relaxed);
            let (reply, answer) = oneshot::channel();
            self.out.pending.lock().insert(id, reply);
            let message = json!({
                "jsonrpc": "2.0", "id": id, "method": "elicitation/create",
                "params": {
                    "message": format!("Aries asks: {}", request.description),
                    "requestedSchema": {
                        "type": "object",
                        "properties": {"decision": {
                            "type": "string", "title": "Decision",
                            "enum": ["allow", "always_allow", "deny"],
                            "enumNames": ["Allow", "Always allow", "Deny"]
                        }},
                        "required": ["decision"]
                    }
                }
            });
            if self.out.tx.send(message.to_string()).is_err() {
                self.out.pending.lock().remove(&id);
                return Decision::Deny;
            }
            match tokio::time::timeout(ELICIT_TIMEOUT, answer).await {
                Ok(Ok(reply)) => decision_from_elicitation(&reply),
                _ => {
                    self.out.pending.lock().remove(&id);
                    Decision::Deny
                }
            }
        })
    }
}

/// Reads the client's answer to an elicitation request. Anything but a clear
/// accept is a refusal.
pub fn decision_from_elicitation(reply: &Value) -> Decision {
    let result = reply.get("result");
    if result.and_then(|r| r.get("action")).and_then(Value::as_str) != Some("accept") {
        return Decision::Deny;
    }
    match result.and_then(|r| r.pointer("/content/decision")).and_then(Value::as_str) {
        Some("allow") => Decision::Allow,
        Some("always_allow") => Decision::AlwaysAllow,
        _ => Decision::Deny,
    }
}

/// Serves one client until its input ends.
pub async fn serve_lines<R, W>(engine: Arc<McpEngine>, input: R, output: W) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (tx, mut outgoing) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut output = output;
        while let Some(line) = outgoing.recv().await {
            if output.write_all(line.as_bytes()).await.is_err()
                || output.write_all(b"\n").await.is_err()
                || output.flush().await.is_err()
            {
                break;
            }
        }
    });
    let out = Arc::new(Outbound { tx: tx.clone(), pending: Mutex::new(HashMap::new()), next: AtomicI64::new(1_000_000) });
    let session = Arc::new(Session::new());
    let mut reader = BufReader::new(input);
    let mut tasks = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            break;
        }
        if line.len() > MAX_LINE_BYTES {
            let _ = tx.send(error_response(Value::Null, code::INVALID_REQUEST, "message too large").to_string());
            continue;
        }
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                let reply = error_response(Value::Null, code::PARSE_ERROR, &format!("parse error: {error}"));
                let _ = tx.send(reply.to_string());
                continue;
            }
        };
        // An answer to a question this server sent.
        if message.get("method").is_none() {
            if let Some(id) = message.get("id").and_then(Value::as_i64) {
                if let Some(waiter) = out.pending.lock().remove(&id) {
                    let _ = waiter.send(message);
                }
            }
            continue;
        }
        let engine = engine.clone();
        let session = session.clone();
        let tx = tx.clone();
        let out = out.clone();
        tasks.push(tokio::spawn(async move {
            let is_initialize = message.get("method").and_then(Value::as_str) == Some("initialize");
            let reply = engine.handle(&session, message).await;
            if is_initialize && session.client_can_elicit() {
                session.set_approver(Some(Arc::new(ElicitApprover { out })));
            }
            if let Some(reply) = reply {
                let _ = tx.send(reply.to_string());
            }
        }));
    }
    for task in tasks {
        let _ = task.await;
    }
    drop(tx);
    drop(out);
    let _ = writer.await;
    Ok(())
}

/// Serves the process's own standard input and output.
pub async fn serve_stdio(engine: Arc<McpEngine>) -> std::io::Result<()> {
    serve_lines(engine, tokio::io::stdin(), tokio::io::stdout()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;
    use crate::safety::{Gate, NoAudit, Policy};
    use tokio::io::AsyncReadExt;

    fn engine() -> Arc<McpEngine> {
        let gate = Arc::new(Gate::new(Policy::default(), false, Arc::new(NoAudit), None));
        Arc::new(McpEngine::new(Arc::new(FakeHost::new("https://a.test/")), gate, None))
    }

    async fn run(input: &str) -> Vec<Value> {
        let (mut client, server) = tokio::io::duplex(1 << 20);
        serve_lines(engine(), input.as_bytes(), server).await.unwrap();
        let mut text = String::new();
        client.read_to_string(&mut text).await.unwrap();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[tokio::test]
    async fn one_reply_line_per_request() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#, "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, "\n",
        );
        let replies = run(input).await;
        assert_eq!(replies.len(), 2);
        assert!(replies.iter().any(|r| r["id"] == 1 && r["result"]["serverInfo"].is_object()));
        assert!(replies.iter().any(|r| r["id"] == 2));
    }

    #[tokio::test]
    async fn bad_json_gets_a_parse_error_and_the_loop_goes_on() {
        let input = "{not json\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n";
        let replies = run(input).await;
        assert!(replies.iter().any(|r| r["error"]["code"] == code::PARSE_ERROR));
        // ping before initialize is refused, but it is answered.
        assert!(replies.iter().any(|r| r["id"] == 3));
    }

    #[test]
    fn elicitation_answers_map_to_decisions() {
        let accept = |d: &str| json!({"result": {"action": "accept", "content": {"decision": d}}});
        assert_eq!(decision_from_elicitation(&accept("allow")), Decision::Allow);
        assert_eq!(decision_from_elicitation(&accept("always_allow")), Decision::AlwaysAllow);
        assert_eq!(decision_from_elicitation(&accept("deny")), Decision::Deny);
        assert_eq!(decision_from_elicitation(&accept("garbage")), Decision::Deny);
        assert_eq!(decision_from_elicitation(&json!({"result": {"action": "decline"}})), Decision::Deny);
        assert_eq!(decision_from_elicitation(&json!({"error": {"code": -1}})), Decision::Deny);
    }
}
