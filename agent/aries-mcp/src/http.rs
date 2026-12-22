//! MCP over local streamable HTTP: one endpoint, `POST /mcp`.
//!
//! * Binds to 127.0.0.1 only.
//! * Every request needs `Authorization: Bearer <token>`. The token is random
//!   per start, printed once and stored in the profile folder with
//!   owner-only permissions.
//! * `Host` must be a loopback name with this port. `Origin`, when present,
//!   must be a loopback origin on this port or in the allow list. This
//!   blocks DNS rebinding and web pages that try to reach the server.
//! * Replies are plain JSON (`application/json`). The server never opens a
//!   server-to-client stream, so `GET /mcp` answers 405.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use parking_lot::Mutex;
use serde_json::Value;

use crate::profile::{constant_time_eq, random_token};
use crate::server::{McpEngine, Session, code, error_response};

const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_SESSIONS: usize = 64;
const SESSION_HEADER: &str = "mcp-session-id";

#[derive(Clone)]
struct HttpState {
    engine: Arc<McpEngine>,
    token: Arc<String>,
    port: u16,
    allowed_origins: Arc<Vec<String>>,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
}

/// Binds the listener on 127.0.0.1. Port 0 picks a free port.
pub async fn bind(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(("127.0.0.1", port)).await
}

/// Serves until the process stops. `allowed_origins` are extra web origins
/// (exact match, such as `http://localhost:5173`) that may call the server.
pub async fn serve(
    listener: tokio::net::TcpListener,
    engine: Arc<McpEngine>,
    token: String,
    allowed_origins: Vec<String>,
) -> std::io::Result<()> {
    let port = listener.local_addr()?.port();
    let state = HttpState {
        engine,
        token: Arc::new(token),
        port,
        allowed_origins: Arc::new(allowed_origins),
        sessions: Arc::new(Mutex::new(HashMap::new())),
    };
    let app = Router::new()
        .route("/mcp", post(post_mcp).get(method_not_allowed).delete(delete_mcp))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state);
    axum::serve(listener, app).await
}

/// `Host` must be `localhost` or a loopback IP, with this port.
pub fn host_ok(value: &str, port: u16) -> bool {
    let (host, rest) = if let Some(stripped) = value.strip_prefix('[') {
        match stripped.split_once(']') {
            Some((inside, rest)) => (inside, rest),
            None => return false,
        }
    } else {
        match value.rsplit_once(':') {
            Some((host, _)) => (host, &value[host.len()..]),
            None => (value, ""),
        }
    };
    let port_ok = match rest.strip_prefix(':') {
        Some(text) => text.parse::<u16>().is_ok_and(|p| p == port),
        None => false,
    };
    let host_ok = host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    host_ok && port_ok
}

/// `Origin` may be absent (command-line clients), a loopback origin on this
/// port, or listed.
pub fn origin_ok(origin: Option<&str>, port: u16, allowed: &[String]) -> bool {
    let Some(origin) = origin else { return true };
    if allowed.iter().any(|a| a == origin) {
        return true;
    }
    let Ok(url) = url::Url::parse(origin) else { return false };
    if url.scheme() != "http" || url.port() != Some(port) {
        return false;
    }
    match url.host_str() {
        Some(host) => {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        }
        None => false,
    }
}

/// Pulls the token out of `Authorization: Bearer ...`.
pub fn bearer(value: &str) -> Option<&str> {
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token.trim())
}

fn guard(headers: &HeaderMap, token: &str, port: u16, allowed: &[String]) -> Result<(), (StatusCode, &'static str)> {
    let text = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    match text(header::HOST) {
        Some(host) if host_ok(host, port) => {}
        _ => return Err((StatusCode::FORBIDDEN, "Host must be a loopback address with this port")),
    }
    let origin_value = headers.get(header::ORIGIN);
    let origin = match origin_value {
        None => None,
        Some(v) => match v.to_str() {
            Ok(s) => Some(s),
            Err(_) => return Err((StatusCode::FORBIDDEN, "bad Origin")),
        },
    };
    if !origin_ok(origin, port, allowed) {
        return Err((StatusCode::FORBIDDEN, "Origin is not allowed"));
    }
    match text(header::AUTHORIZATION).and_then(bearer) {
        Some(given) if constant_time_eq(given, token) => Ok(()),
        _ => Err((StatusCode::UNAUTHORIZED, "missing or wrong bearer token")),
    }
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    let mut response = (status, text).into_response();
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
}

fn json_response(status: StatusCode, body: &Value, session: Option<&str>) -> Response {
    let mut response = (
        status,
        [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "no-store")],
        body.to_string(),
    )
        .into_response();
    if let Some(id) = session {
        if let Ok(value) = HeaderValue::from_str(id) {
            response.headers_mut().insert(HeaderName::from_static(SESSION_HEADER), value);
        }
    }
    response
}

fn is_initialize(message: &Value) -> bool {
    message.get("method").and_then(Value::as_str) == Some("initialize")
}

async fn post_mcp(State(state): State<HttpState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err((status, text)) = guard(&headers, &state.token, state.port, &state.allowed_origins) {
        return plain(status, text);
    }
    let message: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            let reply = error_response(Value::Null, code::PARSE_ERROR, &format!("parse error: {error}"));
            return json_response(StatusCode::BAD_REQUEST, &reply, None);
        }
    };
    let (session, new_id) = if is_initialize(&message) {
        let mut sessions = state.sessions.lock();
        if sessions.len() >= MAX_SESSIONS {
            return plain(StatusCode::SERVICE_UNAVAILABLE, "too many sessions");
        }
        let id = random_token()[..32].to_owned();
        let session = Arc::new(Session::new());
        sessions.insert(id.clone(), session.clone());
        (session, Some(id))
    } else {
        let Some(id) = headers.get(SESSION_HEADER).and_then(|v| v.to_str().ok()) else {
            return plain(StatusCode::BAD_REQUEST, "missing Mcp-Session-Id header");
        };
        let found = state.sessions.lock().get(id).cloned();
        match found {
            Some(session) => (session, None),
            None => return plain(StatusCode::NOT_FOUND, "unknown session; send initialize again"),
        }
    };
    match state.engine.handle(&session, message).await {
        Some(reply) => json_response(StatusCode::OK, &reply, new_id.as_deref()),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn method_not_allowed() -> Response {
    let mut response = StatusCode::METHOD_NOT_ALLOWED.into_response();
    response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("POST, DELETE"));
    response
}

async fn delete_mcp(State(state): State<HttpState>, headers: HeaderMap) -> Response {
    if let Err((status, text)) = guard(&headers, &state.token, state.port, &state.allowed_origins) {
        return plain(status, text);
    }
    let removed = headers
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|id| state.sessions.lock().remove(id));
    if removed.is_some() { StatusCode::OK.into_response() } else { StatusCode::NOT_FOUND.into_response() }
}

/// The address the server printed for clients.
pub fn endpoint_url(addr: SocketAddr) -> String {
    format!("http://127.0.0.1:{}/mcp", addr.port())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::fake::FakeHost;
    use crate::safety::{Gate, NoAudit, Policy};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn host_header_must_be_loopback_with_the_port() {
        assert!(host_ok("127.0.0.1:8123", 8123));
        assert!(host_ok("localhost:8123", 8123));
        assert!(host_ok("[::1]:8123", 8123));
        assert!(!host_ok("127.0.0.1:9999", 8123));
        assert!(!host_ok("127.0.0.1", 8123));
        assert!(!host_ok("evil.test:8123", 8123));
        assert!(!host_ok("10.0.0.5:8123", 8123));
        assert!(!host_ok("[::1", 8123));
    }

    #[test]
    fn origin_rules() {
        assert!(origin_ok(None, 8123, &[]));
        assert!(origin_ok(Some("http://127.0.0.1:8123"), 8123, &[]));
        assert!(origin_ok(Some("http://localhost:8123"), 8123, &[]));
        assert!(!origin_ok(Some("https://evil.test"), 8123, &[]));
        assert!(!origin_ok(Some("http://localhost:5173"), 8123, &[]));
        assert!(!origin_ok(Some("null"), 8123, &[]));
        assert!(origin_ok(Some("http://localhost:5173"), 8123, &["http://localhost:5173".to_owned()]));
    }

    #[test]
    fn bearer_parsing() {
        assert_eq!(bearer("Bearer abc"), Some("abc"));
        assert_eq!(bearer("bearer abc"), Some("abc"));
        assert_eq!(bearer("Basic abc"), None);
        assert_eq!(bearer("abc"), None);
    }

    #[test]
    fn guard_checks_host_origin_and_token_in_order() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8123"));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer secret"));
        assert!(guard(&headers, "secret", 8123, &[]).is_ok());
        assert_eq!(guard(&headers, "other", 8123, &[]).unwrap_err().0, StatusCode::UNAUTHORIZED);
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://evil.test"));
        assert_eq!(guard(&headers, "secret", 8123, &[]).unwrap_err().0, StatusCode::FORBIDDEN);
        headers.remove(header::ORIGIN);
        headers.insert(header::HOST, HeaderValue::from_static("evil.test"));
        assert_eq!(guard(&headers, "secret", 8123, &[]).unwrap_err().0, StatusCode::FORBIDDEN);
    }

    async fn request(port: u16, extra_headers: &str, body: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        String::from_utf8_lossy(&raw).into_owned()
    }

    #[tokio::test]
    async fn serves_initialize_with_a_token_and_refuses_without() {
        let gate = Arc::new(Gate::new(Policy::default(), false, Arc::new(NoAudit), None));
        let engine = Arc::new(McpEngine::new(Arc::new(FakeHost::new("https://a.test/")), gate, None));
        let listener = bind(0).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve(listener, engine, "tok".to_owned(), Vec::new()));

        let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
        let refused = request(port, "", body).await;
        assert!(refused.starts_with("HTTP/1.1 401"), "{refused}");

        let ok = request(port, "Authorization: Bearer tok\r\n", body).await;
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.to_ascii_lowercase().contains("mcp-session-id:"));
        assert!(ok.contains("\"serverInfo\""));

        let rebinding = request(port, "Authorization: Bearer tok\r\nOrigin: https://evil.test\r\n", body).await;
        assert!(rebinding.starts_with("HTTP/1.1 403"), "{rebinding}");

        let no_session = request(
            port,
            "Authorization: Bearer tok\r\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        )
        .await;
        assert!(no_session.starts_with("HTTP/1.1 400"), "{no_session}");
    }
}
