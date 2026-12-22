// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Request bodies for each provider protocol.

use std::time::Duration;

use aries_ai_catalog::{ProviderConfig, ProviderKind};
use aries_ai_credentials::Secret;
use aries_ai_transport::{HttpRequest, Method};
use serde_json::{Value, json};

use crate::{ChatMessage, Role, ToolSpec};

const CHAT_TIMEOUT: Duration = Duration::from_secs(300);
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
const ANTHROPIC_VERSION: &str = "2023-06-01";
const ANTHROPIC_MAX_TOKENS: u32 = 4096;

fn root(provider: &ProviderConfig) -> &str {
    provider.base_url.trim_end_matches('/')
}

fn auth_headers(provider: &ProviderConfig, key: Option<&Secret>) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_owned(), "application/json".to_owned())];
    match (provider.kind, key) {
        (ProviderKind::OpenAiCompatible, Some(key)) => {
            headers.push(("Authorization".into(), format!("Bearer {}", key.expose())));
        }
        (ProviderKind::Anthropic, key) => {
            headers.push(("anthropic-version".into(), ANTHROPIC_VERSION.into()));
            if let Some(key) = key {
                headers.push(("x-api-key".into(), key.expose().to_owned()));
            }
        }
        (ProviderKind::Ollama, Some(key)) => {
            headers.push(("Authorization".into(), format!("Bearer {}", key.expose())));
        }
        _ => {}
    }
    headers
}

/// Builds the streaming chat request.
pub fn build_chat_request(
    provider: &ProviderConfig,
    key: Option<&Secret>,
    model: &str,
    messages: &[ChatMessage],
    tools: &[ToolSpec],
) -> HttpRequest {
    let (path, body) = match provider.kind {
        ProviderKind::OpenAiCompatible => ("/chat/completions", openai_body(model, messages, tools)),
        ProviderKind::Anthropic => ("/v1/messages", anthropic_body(model, messages, tools)),
        ProviderKind::Ollama => ("/api/chat", ollama_body(model, messages, tools)),
    };
    HttpRequest {
        method: Method::Post,
        url: format!("{}{}", root(provider), path),
        headers: auth_headers(provider, key),
        body: Some(body.to_string().into_bytes()),
        timeout: CHAT_TIMEOUT,
    }
}

/// Builds the model-list request.
pub fn build_models_request(provider: &ProviderConfig, key: Option<&Secret>) -> HttpRequest {
    let path = match provider.kind {
        ProviderKind::OpenAiCompatible => "/models",
        ProviderKind::Anthropic => "/v1/models",
        ProviderKind::Ollama => "/api/tags",
    };
    HttpRequest {
        method: Method::Get,
        url: format!("{}{}", root(provider), path),
        headers: auth_headers(provider, key),
        body: None,
        timeout: LIST_TIMEOUT,
    }
}

/// Reads model ids out of a model-list response.
pub fn parse_models(kind: ProviderKind, body: &[u8]) -> Option<Vec<String>> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let (array, field) = match kind {
        ProviderKind::OpenAiCompatible | ProviderKind::Anthropic => (value.get("data")?, "id"),
        ProviderKind::Ollama => (value.get("models")?, "name"),
    };
    let mut ids: Vec<String> = array
        .as_array()?
        .iter()
        .filter_map(|entry| entry.get(field)?.as_str().map(str::to_owned))
        .collect();
    ids.sort();
    Some(ids)
}

fn tool_defs_openai(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            json!({"type": "function", "function": {
                "name": t.name, "description": t.description, "parameters": t.parameters}})
        })
        .collect()
}

fn openai_body(model: &str, messages: &[ChatMessage], tools: &[ToolSpec]) -> Value {
    let wire: Vec<Value> = messages
        .iter()
        .map(|m| match m.role {
            Role::System => json!({"role": "system", "content": m.content}),
            Role::User => json!({"role": "user", "content": m.content}),
            Role::Tool => json!({
                "role": "tool",
                "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
                "content": m.content}),
            Role::Assistant if m.tool_calls.is_empty() => {
                json!({"role": "assistant", "content": m.content})
            }
            Role::Assistant => {
                let calls: Vec<Value> = m
                    .tool_calls
                    .iter()
                    .map(|c| {
                        json!({"id": c.id, "type": "function", "function": {
                            "name": c.name, "arguments": c.arguments.to_string()}})
                    })
                    .collect();
                let content = if m.content.is_empty() { Value::Null } else { json!(m.content) };
                json!({"role": "assistant", "content": content, "tool_calls": calls})
            }
        })
        .collect();
    let mut body = json!({"model": model, "messages": wire, "stream": true});
    if !tools.is_empty() {
        body["tools"] = Value::Array(tool_defs_openai(tools));
    }
    body
}

fn ollama_body(model: &str, messages: &[ChatMessage], tools: &[ToolSpec]) -> Value {
    let wire: Vec<Value> = messages
        .iter()
        .map(|m| match m.role {
            Role::System => json!({"role": "system", "content": m.content}),
            Role::User => json!({"role": "user", "content": m.content}),
            Role::Tool => json!({
                "role": "tool",
                "tool_name": m.tool_name.clone().unwrap_or_default(),
                "content": m.content}),
            Role::Assistant => {
                let calls: Vec<Value> = m
                    .tool_calls
                    .iter()
                    .map(|c| json!({"function": {"name": c.name, "arguments": c.arguments}}))
                    .collect();
                let mut v = json!({"role": "assistant", "content": m.content});
                if !calls.is_empty() {
                    v["tool_calls"] = Value::Array(calls);
                }
                v
            }
        })
        .collect();
    let mut body = json!({"model": model, "messages": wire, "stream": true});
    if !tools.is_empty() {
        body["tools"] = Value::Array(tool_defs_openai(tools));
    }
    body
}

fn anthropic_body(model: &str, messages: &[ChatMessage], tools: &[ToolSpec]) -> Value {
    // Anthropic takes the system prompt separately, and wants all results for
    // one assistant turn together in a single user message.
    let system: Vec<&str> = messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.content.as_str())
        .collect();
    let mut wire: Vec<Value> = Vec::new();
    for m in messages {
        match m.role {
            Role::System => {}
            Role::User => wire.push(json!({"role": "user", "content": m.content})),
            Role::Assistant => {
                let mut blocks: Vec<Value> = Vec::new();
                if !m.content.is_empty() {
                    blocks.push(json!({"type": "text", "text": m.content}));
                }
                for c in &m.tool_calls {
                    blocks.push(json!({"type": "tool_use", "id": c.id, "name": c.name, "input": c.arguments}));
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": "(no reply)"}));
                }
                wire.push(json!({"role": "assistant", "content": blocks}));
            }
            Role::Tool => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                    "content": m.content});
                let merged = wire.last_mut().is_some_and(|last| {
                    let is_results = last["role"] == "user"
                        && last["content"]
                            .as_array()
                            .is_some_and(|a| a.first().is_some_and(|b| b["type"] == "tool_result"));
                    if is_results {
                        if let Some(array) = last["content"].as_array_mut() {
                            array.push(block.clone());
                        }
                    }
                    is_results
                });
                if !merged {
                    wire.push(json!({"role": "user", "content": [block]}));
                }
            }
        }
    }
    let mut body = json!({
        "model": model,
        "max_tokens": ANTHROPIC_MAX_TOKENS,
        "stream": true,
        "messages": wire});
    if !system.is_empty() {
        body["system"] = json!(system.join("\n\n"));
    }
    if !tools.is_empty() {
        let defs: Vec<Value> = tools
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters}))
            .collect();
        body["tools"] = Value::Array(defs);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use aries_ai_catalog::builtin_providers;

    #[test]
    fn anthropic_merges_tool_results_and_splits_system() {
        let call = crate::ToolCall { id: "t1".into(), name: "x".into(), arguments: json!({}) };
        let mut assistant = ChatMessage::new(Role::Assistant, "");
        assistant.tool_calls = vec![call.clone()];
        let messages = vec![
            ChatMessage::new(Role::System, "sys"),
            ChatMessage::new(Role::User, "hi"),
            assistant,
            ChatMessage::tool_result(&call, "a"),
            ChatMessage::tool_result(&call, "b"),
        ];
        let body = anthropic_body("m", &messages, &[]);
        assert_eq!(body["system"], "sys");
        assert_eq!(body["messages"].as_array().unwrap().len(), 3);
        assert_eq!(body["messages"][2]["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn urls_are_built_from_base() {
        let providers = builtin_providers();
        let req = build_chat_request(&providers[0], None, "m", &[], &[]);
        assert_eq!(req.url, "https://api.openai.com/v1/chat/completions");
        let req = build_models_request(&providers[2], None);
        assert_eq!(req.url, "http://127.0.0.1:11434/api/tags");
    }
}
