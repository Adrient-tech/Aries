// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! HTTP transport for provider calls.
//!
//! Role matches `agent-provider-transport` (the upstream UI, MPL-2.0). That
//! crate wraps reqwest + rig inside a large policy layer; Aries already ships
//! libcurl for the engine, so this uses the `curl` crate (blocking, run on
//! tokio's blocking pool) and adds no async HTTP stack.
//!
//! Rules: redirects are never followed (a redirect could carry the key to
//! another host), header values are checked for line breaks, and `Debug`
//! never prints headers.

use std::cell::Cell;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use curl::easy::{Easy, List};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

/// Largest non-streamed response body we keep.
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Largest error body kept from a failed streamed call.
pub const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;

/// Shared stop signal for a running call.
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    /// A fresh, not-cancelled flag.
    pub fn new() -> Self {
        Self::default()
    }
    /// Asks the running call to stop.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    /// True once [`cancel`](Self::cancel) was called.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// HTTP method; providers only need these two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// GET
    Get,
    /// POST
    Post,
}

/// One request. Header values may hold API keys, so `Debug` hides them.
#[derive(Clone)]
pub struct HttpRequest {
    /// Method.
    pub method: Method,
    /// Absolute URL (already validated by the caller).
    pub url: String,
    /// Header name/value pairs.
    pub headers: Vec<(String, String)>,
    /// Body for POST.
    pub body: Option<Vec<u8>>,
    /// Whole-call time limit.
    pub timeout: Duration,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &format_args!("<{} hidden>", self.headers.len()))
            .field("body_bytes", &self.body.as_ref().map(Vec::len))
            .finish()
    }
}

/// Result of a finished call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status (0 if no response line arrived).
    pub status: u32,
    /// Response headers of the last response, names lower-cased. Used by the
    /// MCP client to read `mcp-session-id`.
    pub headers: Vec<(String, String)>,
    /// Whole body for [`CurlClient::send`]; for streamed calls only the
    /// first [`MAX_ERROR_BODY_BYTES`] of an error body (status >= 400).
    pub body: Vec<u8>,
}

/// Transport failure. Messages never include request headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// The caller cancelled.
    Cancelled,
    /// A header name or value is unusable.
    BadHeader,
    /// Network or TLS failure.
    Network(String),
    /// Response body exceeded the cap.
    TooLarge,
    /// The blocking task died.
    Internal,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::BadHeader => f.write_str("invalid header"),
            Self::Network(message) => write!(f, "network error: {message}"),
            Self::TooLarge => f.write_str("response too large"),
            Self::Internal => f.write_str("internal transport error"),
        }
    }
}

impl std::error::Error for TransportError {}

/// libcurl-backed client. Cheap to clone; holds no connection state.
#[derive(Debug, Clone, Default)]
pub struct CurlClient;

enum Sink {
    /// Keep the whole body.
    Collect,
    /// Forward body chunks; keep only an error body.
    Channel(UnboundedSender<Vec<u8>>),
}

impl CurlClient {
    /// New client.
    pub fn new() -> Self {
        Self
    }

    /// Runs a call and returns the whole response.
    pub async fn send(
        &self,
        request: HttpRequest,
        cancel: CancelFlag,
    ) -> Result<HttpResponse, TransportError> {
        tokio::task::spawn_blocking(move || perform(request, cancel, Sink::Collect))
            .await
            .map_err(|_| TransportError::Internal)?
    }

    /// Starts a streaming call on the blocking pool. Body chunks of a
    /// successful (< 400) response arrive on `chunks`; the sender is dropped
    /// when the call ends, so `recv()` returning `None` means "done". Await the
    /// returned handle afterwards for status and any error body.
    pub fn stream(
        &self,
        request: HttpRequest,
        cancel: CancelFlag,
        chunks: UnboundedSender<Vec<u8>>,
    ) -> JoinHandle<Result<HttpResponse, TransportError>> {
        tokio::task::spawn_blocking(move || perform(request, cancel, Sink::Channel(chunks)))
    }
}

fn header_ok(name: &str, value: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

fn net(error: curl::Error) -> TransportError {
    TransportError::Network(error.description().to_owned())
}

fn perform(
    request: HttpRequest,
    cancel: CancelFlag,
    sink: Sink,
) -> Result<HttpResponse, TransportError> {
    if cancel.is_cancelled() {
        return Err(TransportError::Cancelled);
    }
    let mut easy = Easy::new();
    easy.url(&request.url).map_err(net)?;
    easy.follow_location(false).map_err(net)?;
    easy.useragent("Aries").map_err(net)?;
    easy.connect_timeout(Duration::from_secs(15)).map_err(net)?;
    easy.timeout(request.timeout).map_err(net)?;
    easy.progress(true).map_err(net)?;

    let mut list = List::new();
    for (name, value) in &request.headers {
        if !header_ok(name, value) {
            return Err(TransportError::BadHeader);
        }
        list.append(&format!("{name}: {value}")).map_err(net)?;
    }
    easy.http_headers(list).map_err(net)?;
    if request.method == Method::Post {
        easy.post(true).map_err(net)?;
        easy.post_fields_copy(request.body.as_deref().unwrap_or(&[]))
            .map_err(net)?;
    }

    let status = Cell::new(0u32);
    let response_headers: std::cell::RefCell<Vec<(String, String)>> = std::cell::RefCell::new(Vec::new());
    let mut body: Vec<u8> = Vec::new();
    let mut too_large = false;
    let result = {
        let mut transfer = easy.transfer();
        transfer
            .header_function(|line| {
                // Last status line wins (proxies/100-continue send several).
                if let Ok(text) = std::str::from_utf8(line) {
                    if text.starts_with("HTTP/") {
                        if let Some(code) = text.split_whitespace().nth(1) {
                            status.set(code.parse().unwrap_or(0));
                        }
                        // A new status line starts a new header block.
                        response_headers.borrow_mut().clear();
                    } else if let Some((name, value)) = text.split_once(':') {
                        response_headers
                            .borrow_mut()
                            .push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
                    }
                }
                true
            })
            .map_err(net)?;
        transfer
            .progress_function(|_, _, _, _| !cancel.is_cancelled())
            .map_err(net)?;
        transfer
            .write_function(|data| {
                let failed = status.get() >= 400;
                match &sink {
                    Sink::Collect => {
                        if body.len() + data.len() > MAX_BODY_BYTES {
                            too_large = true;
                            return Ok(0);
                        }
                        body.extend_from_slice(data);
                    }
                    Sink::Channel(tx) => {
                        if failed {
                            let room = MAX_ERROR_BODY_BYTES.saturating_sub(body.len());
                            body.extend_from_slice(&data[..data.len().min(room)]);
                        } else if tx.send(data.to_vec()).is_err() {
                            return Ok(0); // receiver gone: stop downloading
                        }
                    }
                }
                Ok(data.len())
            })
            .map_err(net)?;
        transfer.perform()
    };

    if cancel.is_cancelled() {
        return Err(TransportError::Cancelled);
    }
    if too_large {
        return Err(TransportError::TooLarge);
    }
    result.map_err(net)?;
    Ok(HttpResponse { status: status.get(), headers: response_headers.into_inner(), body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_headers() {
        let request = HttpRequest {
            method: Method::Post,
            url: "https://example.com".into(),
            headers: vec![("Authorization".into(), "Bearer sk-secret".into())],
            body: None,
            timeout: Duration::from_secs(1),
        };
        assert!(!format!("{request:?}").contains("sk-secret"));
    }

    #[test]
    fn header_injection_is_rejected() {
        assert!(!header_ok("X-A", "a\r\nB: c"));
        assert!(header_ok("X-A", "ok"));
    }
}
