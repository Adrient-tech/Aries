// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Provider wire formats and streaming chat.
//!
//! Role matches `agent-runtime` / `agentic` provider code
//! (the upstream UI, MPL-2.0), reduced to what the Aries panel needs: build the
//! request for OpenAI-compatible, Anthropic and Ollama servers, and decode
//! their streamed replies into text and tool calls. No pricing, receipts or
//! policy engine.

mod decode;
mod request;

pub use decode::StreamDecoder;
pub use request::{build_models_request, build_chat_request, parse_models};

use aries_ai_catalog::ProviderConfig;
use aries_ai_credentials::Secret;
use aries_ai_transport::{CancelFlag, CurlClient, TransportError};
use serde_json::Value;

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Instructions for the model.
    System,
    /// The person.
    User,
    /// The model.
    Assistant,
    /// Result of a tool call.
    Tool,
}

/// A tool the model asked to run.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    /// Call id (provider's, or generated for Ollama).
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Arguments object.
    pub arguments: Value,
}

/// One chat message.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatMessage {
    /// Author.
    pub role: Role,
    /// Text (tool output for `Role::Tool`).
    pub content: String,
    /// Tool calls made by an assistant message.
    pub tool_calls: Vec<ToolCall>,
    /// For `Role::Tool`: id of the call this answers.
    pub tool_call_id: Option<String>,
    /// For `Role::Tool`: name of the tool.
    pub tool_name: Option<String>,
}

impl ChatMessage {
    /// Plain message of `role`.
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self { role, content: content.into(), tool_calls: Vec::new(), tool_call_id: None, tool_name: None }
    }
    /// Tool result for `call`.
    pub fn tool_result(call: &ToolCall, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call.id.clone()),
            tool_name: Some(call.name.clone()),
        }
    }
}

/// A tool offered to the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    /// Name (`a-z0-9_`).
    pub name: String,
    /// What it does.
    pub description: String,
    /// JSON Schema of the arguments object.
    pub parameters: Value,
}

/// Decoded piece of a streamed reply.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// Text to append to the reply.
    Text(String),
    /// A complete tool call.
    ToolCall(ToolCall),
    /// Provider-reported error inside the stream.
    Error(String),
    /// The reply is complete.
    Done,
}

/// Failure of a chat or model-list call.
#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeError {
    /// Provider needs a key and none is saved.
    MissingKey,
    /// Network layer failed.
    Transport(TransportError),
    /// Provider answered with an error status (message is trimmed).
    Provider { status: u32, message: String },
    /// Reply could not be understood.
    BadResponse,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingKey => f.write_str("no API key saved for this provider"),
            Self::Transport(error) => write!(f, "{error}"),
            Self::Provider { status, message } => write!(f, "provider error {status}: {message}"),
            Self::BadResponse => f.write_str("unreadable provider response"),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<TransportError> for RuntimeError {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

/// What one streamed call produced.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatOutcome {
    /// Full reply text.
    pub text: String,
    /// Tool calls requested.
    pub tool_calls: Vec<ToolCall>,
}

/// Pulls a short human message out of a provider error body without echoing
/// more than 300 characters.
pub fn error_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let message = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("error"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| text.to_string());
    message.chars().take(300).collect()
}

/// Streams one chat call. `on_event` sees text and tool calls as they arrive.
pub async fn chat_stream(
    client: &CurlClient,
    provider: &ProviderConfig,
    key: Option<&Secret>,
    model: &str,
    messages: &[ChatMessage],
    tools: &[ToolSpec],
    cancel: &CancelFlag,
    on_event: &mut (dyn FnMut(&ChatEvent) + Send),
) -> Result<ChatOutcome, RuntimeError> {
    if provider.key_name.is_some() && key.is_none() {
        return Err(RuntimeError::MissingKey);
    }
    let request = build_chat_request(provider, key, model, messages, tools);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let handle = client.stream(request, cancel.clone(), tx);

    let mut decoder = StreamDecoder::new(provider.kind);
    let mut outcome = ChatOutcome::default();
    let mut stream_error: Option<String> = None;
    let mut absorb = |events: Vec<ChatEvent>, on_event: &mut (dyn FnMut(&ChatEvent) + Send)| {
        for event in events {
            on_event(&event);
            match event {
                ChatEvent::Text(text) => outcome.text.push_str(&text),
                ChatEvent::ToolCall(call) => outcome.tool_calls.push(call),
                ChatEvent::Error(message) => stream_error = Some(message),
                ChatEvent::Done => {}
            }
        }
    };
    while let Some(chunk) = rx.recv().await {
        absorb(decoder.feed(&chunk), &mut *on_event);
    }
    let response = handle.await.map_err(|_| TransportError::Internal)??;
    if response.status >= 400 {
        return Err(RuntimeError::Provider {
            status: response.status,
            message: error_message(&response.body),
        });
    }
    absorb(decoder.finish(), &mut *on_event);
    if let Some(message) = stream_error {
        return Err(RuntimeError::Provider { status: response.status, message });
    }
    Ok(outcome)
}

/// Asks the provider which models it serves.
pub async fn list_models(
    client: &CurlClient,
    provider: &ProviderConfig,
    key: Option<&Secret>,
    cancel: &CancelFlag,
) -> Result<Vec<String>, RuntimeError> {
    if provider.key_name.is_some() && key.is_none() {
        return Err(RuntimeError::MissingKey);
    }
    let response = client
        .send(build_models_request(provider, key), cancel.clone())
        .await?;
    if response.status >= 400 {
        return Err(RuntimeError::Provider {
            status: response.status,
            message: error_message(&response.body),
        });
    }
    parse_models(provider.kind, &response.body).ok_or(RuntimeError::BadResponse)
}
