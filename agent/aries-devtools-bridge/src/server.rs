//! HTTP routes: target discovery, the frontend files and the WebSocket.

use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::{
    Router,
    extract::{Path as UrlPath, State, ws::WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;

use crate::{Config, TabDelegate, session};

pub(crate) struct Shared {
    pub delegate: Arc<dyn TabDelegate>,
    pub frontend_dir: PathBuf,
    pub port: u16,
}

type App = Arc<Shared>;

/// Binds the listener now (so the port is known) and serves on a new thread.
pub(crate) fn spawn(config: Config, delegate: Arc<dyn TabDelegate>) -> std::io::Result<SocketAddr> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", config.port))?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let shared = Arc::new(Shared {
        delegate,
        frontend_dir: config.frontend_dir,
        port: addr.port(),
    });
    std::thread::Builder::new()
        .name("aries-devtools".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(async move {
                let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
                    return;
                };
                let router = Router::new()
                    .route("/json/version", get(version))
                    .route("/json", get(list))
                    .route("/json/list", get(list))
                    .route("/devtools/page/{id}", get(socket))
                    .route("/devtools/{*file}", get(file))
                    .with_state(shared);
                let _ = axum::serve(listener, router).await;
            });
        })?;
    Ok(addr)
}

/// The `Host` header must name the loopback address (against DNS rebinding).
fn host_ok(shared: &Shared, headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    host == format!("127.0.0.1:{}", shared.port) || host == format!("localhost:{}", shared.port)
}

async fn version(State(shared): State<App>, headers: HeaderMap) -> Response {
    if !host_ok(&shared, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    axum::Json(json!({
        "Browser": "Aries",
        "Protocol-Version": "1.3",
        "User-Agent": "Aries",
    }))
    .into_response()
}

async fn list(State(shared): State<App>, headers: HeaderMap) -> Response {
    if !host_ok(&shared, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let delegate = Arc::clone(&shared.delegate);
    let tabs = tokio::task::spawn_blocking(move || delegate.tabs())
        .await
        .unwrap_or_default();
    let port = shared.port;
    let items: Vec<_> = tabs
        .iter()
        .map(|tab| {
            let id = format!("tab-{}", tab.id);
            json!({
                "id": id,
                "type": "page",
                "title": tab.title,
                "url": tab.url,
                "description": "",
                "devtoolsFrontendUrl": format!("/devtools/inspector.html?ws=127.0.0.1:{port}/devtools/page/{id}"),
                "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/{id}"),
            })
        })
        .collect();
    axum::Json(items).into_response()
}

async fn socket(
    State(shared): State<App>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !host_ok(&shared, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Pages from other origins must not reach the protocol.
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        let own = [
            format!("http://127.0.0.1:{}", shared.port),
            format!("http://localhost:{}", shared.port),
        ];
        if !own.iter().any(|o| o == origin) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let Some(tab) = id.strip_prefix("tab-").and_then(|n| n.parse::<u64>().ok()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let delegate = Arc::clone(&shared.delegate);
    upgrade.on_upgrade(move |socket| session::run(socket, delegate, tab))
}

async fn file(State(shared): State<App>, UrlPath(file): UrlPath<String>, headers: HeaderMap) -> Response {
    if !host_ok(&shared, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let file = percent_encoding::percent_decode_str(&file).decode_utf8_lossy().into_owned();
    let relative = Path::new(&file);
    // Only plain path parts: no `..`, no absolute paths.
    if !relative.components().all(|c| matches!(c, Component::Normal(_))) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = shared.frontend_dir.join(relative);
    match tokio::fs::read(&path).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, mime(&file)), (header::CACHE_CONTROL, "no-cache")], bytes).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "avif" => "image/avif",
        "gif" => "image/gif",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "wasm" => "application/wasm",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}
