//! Connection handling for the extension host.

use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::util::{decode, mime_for, read_request, respond};
use super::{ExtHost, POLL_WAIT};

impl ExtHost {
    pub(super) fn serve(self: Arc<Self>, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        if let Err(error) = self.handle(&mut stream) {
            let _ = respond(&mut stream, 400, "text/plain", error.as_bytes());
        }
        let _ = stream.shutdown(Shutdown::Both);
    }

    fn handle(&self, stream: &mut TcpStream) -> Result<(), String> {
        let request = read_request(stream)?;
        let allowed = [
            format!("127.0.0.1:{}", self.port),
            format!("localhost:{}", self.port),
        ];
        if !allowed.iter().any(|h| h.eq_ignore_ascii_case(&request.host)) {
            return respond(stream, 403, "text/plain", b"bad host").map_err(|e| e.to_string());
        }
        if request.method == "OPTIONS" {
            return respond(stream, 204, "text/plain", b"").map_err(|e| e.to_string());
        }
        let prefix = format!("/{}/", self.key);
        let Some(rest) = request.path.strip_prefix(&prefix) else {
            return respond(stream, 404, "text/plain", b"not found").map_err(|e| e.to_string());
        };
        let (route, query) = rest.split_once('?').unwrap_or((rest, ""));
        let result = if let Some(file) = route.strip_prefix("x/") {
            self.serve_file(stream, file)
        } else if let Some(id) = route.strip_prefix("bg/") {
            match self.background_page(&decode(id)) {
                Some(html) => respond(stream, 200, "text/html; charset=utf-8", html.as_bytes()),
                None => respond(stream, 404, "text/plain", b"no background"),
            }
        } else if route == "api" && request.method == "POST" {
            let reply = self.api(&request.body);
            respond(stream, 200, "application/json", reply.to_string().as_bytes())
        } else if route == "poll" {
            let ctx = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("ctx="))
                .map(decode)
                .unwrap_or_default();
            let events = self.poll(&ctx);
            respond(stream, 200, "application/json", events.to_string().as_bytes())
        } else {
            respond(stream, 404, "text/plain", b"not found")
        };
        result.map_err(|e| e.to_string())
    }

    fn serve_file(&self, stream: &mut TcpStream, file: &str) -> io::Result<()> {
        let file = file.split(['?', '#']).next().unwrap_or("");
        let Some((id, path)) = file.split_once('/') else {
            return respond(stream, 404, "text/plain", b"not found");
        };
        let id = decode(id);
        let path = decode(path);
        let enabled = self.repo.get(&id).is_some_and(|r| r.enabled);
        let bytes = if enabled { self.repo.read_file(&id, &path) } else { None };
        let (Some(bytes), Some(manifest)) = (bytes, self.repo.manifest(&id)) else {
            return respond(stream, 404, "text/plain", b"not found");
        };
        let mime = mime_for(&path);
        if mime.starts_with("text/html") {
            // Extension pages get the API before any of their own scripts.
            let shim = self.shim_source(&id, &manifest, "page", None);
            let mut html = format!(
                "<script>window.chrome={shim};window.browser=window.chrome;</script>"
            );
            html.push_str(&String::from_utf8_lossy(&bytes));
            return respond(stream, 200, mime, html.as_bytes());
        }
        respond(stream, 200, mime, &bytes)
    }

    /// Long poll: returns queued events, `[]` after the wait, or `null` when
    /// the context is unknown (the shim registers again).
    fn poll(&self, ctx: &str) -> Value {
        let deadline = Instant::now() + POLL_WAIT;
        let mut state = self.state.lock();
        loop {
            let Some(entry) = state.ctxs.get_mut(ctx) else {
                return Value::Null;
            };
            entry.seen = Instant::now();
            if !entry.queue.is_empty() {
                return Value::Array(entry.queue.drain(..).collect());
            }
            let now = Instant::now();
            if now >= deadline {
                return json!([]);
            }
            self.cv.wait_for(&mut state, deadline - now);
        }
    }
}
