// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Incremental decoding of streamed replies.
//!
//! OpenAI-compatible and Anthropic stream server-sent events (`data: {json}`
//! lines); Ollama streams one JSON object per line.

use std::collections::BTreeMap;

use aries_ai_catalog::ProviderKind;
use serde_json::Value;

use crate::{ChatEvent, ToolCall};

/// A single line may not grow past this many bytes (guards memory).
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct Partial {
    id: String,
    name: String,
    arguments: String,
}

/// Feed raw body chunks in, get [`ChatEvent`]s out.
pub struct StreamDecoder {
    kind: ProviderKind,
    buffer: Vec<u8>,
    partial: BTreeMap<usize, Partial>,
    generated_ids: usize,
    done: bool,
}

impl StreamDecoder {
    /// Decoder for one reply of `kind`.
    pub fn new(kind: ProviderKind) -> Self {
        Self { kind, buffer: Vec::new(), partial: BTreeMap::new(), generated_ids: 0, done: false }
    }

    /// Decodes a chunk; partial lines are kept for the next call.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<ChatEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line).into_owned();
            self.line(text.trim_end_matches(['\r', '\n']), &mut events);
        }
        if self.buffer.len() > MAX_LINE_BYTES {
            self.buffer.clear();
            events.push(ChatEvent::Error("reply line too long".into()));
        }
        events
    }

    /// Call once the body ended: flushes pending tool calls and reports `Done`.
    pub fn finish(&mut self) -> Vec<ChatEvent> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let rest = std::mem::take(&mut self.buffer);
            let text = String::from_utf8_lossy(&rest).into_owned();
            self.line(text.trim(), &mut events);
        }
        self.flush_all(&mut events);
        events
    }

    fn line(&mut self, line: &str, events: &mut Vec<ChatEvent>) {
        let payload = match self.kind {
            ProviderKind::Ollama => line.trim(),
            _ => match line.strip_prefix("data:") {
                Some(rest) => rest.trim(),
                None => return, // `event:` names, comments, blank separators
            },
        };
        if payload.is_empty() {
            return;
        }
        if payload == "[DONE]" {
            self.flush_all(events);
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            return;
        };
        if let Some(message) = error_text(&value) {
            events.push(ChatEvent::Error(message));
            return;
        }
        match self.kind {
            ProviderKind::OpenAiCompatible => self.openai(&value, events),
            ProviderKind::Anthropic => self.anthropic(&value, events),
            ProviderKind::Ollama => self.ollama(&value, events),
        }
    }

    fn openai(&mut self, value: &Value, events: &mut Vec<ChatEvent>) {
        let Some(choice) = value.pointer("/choices/0") else {
            return;
        };
        if let Some(text) = choice.pointer("/delta/content").and_then(Value::as_str) {
            if !text.is_empty() {
                events.push(ChatEvent::Text(text.to_owned()));
            }
        }
        if let Some(calls) = choice.pointer("/delta/tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let entry = self.partial.entry(index).or_default();
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    entry.id = id.to_owned();
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    entry.name.push_str(name);
                }
                if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    entry.arguments.push_str(args);
                }
            }
        }
        if choice.get("finish_reason").is_some_and(|r| !r.is_null()) {
            self.flush_all(events);
        }
    }

    fn anthropic(&mut self, value: &Value, events: &mut Vec<ChatEvent>) {
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        match value.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                let block = &value["content_block"];
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let entry = self.partial.entry(index).or_default();
                    entry.id = block.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
                    entry.name = block.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
                }
            }
            Some("content_block_delta") => {
                let delta = &value["delta"];
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            events.push(ChatEvent::Text(text.to_owned()));
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(part) = delta.get("partial_json").and_then(Value::as_str) {
                            self.partial.entry(index).or_default().arguments.push_str(part);
                        }
                    }
                    _ => {}
                }
            }
            Some("content_block_stop") => {
                if let Some(partial) = self.partial.remove(&index) {
                    events.push(ChatEvent::ToolCall(finish_call(partial, &mut self.generated_ids)));
                }
            }
            Some("message_stop") => {
                self.flush_all(events);
            }
            _ => {}
        }
    }

    fn ollama(&mut self, value: &Value, events: &mut Vec<ChatEvent>) {
        if let Some(text) = value.pointer("/message/content").and_then(Value::as_str) {
            if !text.is_empty() {
                events.push(ChatEvent::Text(text.to_owned()));
            }
        }
        if let Some(calls) = value.pointer("/message/tool_calls").and_then(Value::as_array) {
            for call in calls {
                let name = call.pointer("/function/name").and_then(Value::as_str).unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                let arguments = call
                    .pointer("/function/arguments")
                    .filter(|a| a.is_object())
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Default::default()));
                self.generated_ids += 1;
                events.push(ChatEvent::ToolCall(ToolCall {
                    id: format!("call_{}", self.generated_ids),
                    name: name.to_owned(),
                    arguments,
                }));
            }
        }
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            self.flush_all(events);
        }
    }

    /// Emits pending tool calls, then `Done` (once).
    fn flush_all(&mut self, events: &mut Vec<ChatEvent>) {
        let pending = std::mem::take(&mut self.partial);
        for (_, partial) in pending {
            if !partial.name.is_empty() {
                events.push(ChatEvent::ToolCall(finish_call(partial, &mut self.generated_ids)));
            }
        }
        if !self.done {
            self.done = true;
            events.push(ChatEvent::Done);
        }
    }
}

fn finish_call(partial: Partial, counter: &mut usize) -> ToolCall {
    let arguments = if partial.arguments.trim().is_empty() {
        Value::Object(Default::default())
    } else {
        serde_json::from_str(&partial.arguments)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Default::default()))
    };
    let id = if partial.id.is_empty() {
        *counter += 1;
        format!("call_{}", *counter)
    } else {
        partial.id
    };
    ToolCall { id, name: partial.name, arguments }
}

fn error_text(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str())
        .unwrap_or("provider error");
    Some(message.chars().take(300).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_text_and_tool_call() {
        let mut d = StreamDecoder::new(ProviderKind::OpenAiCompatible);
        let mut events = d.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n");
        events.extend(d.feed(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"a\\\":\"}}]}}]}\n"));
        events.extend(d.feed(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n"));
        events.extend(d.finish());
        assert_eq!(events[0], ChatEvent::Text("Hi".into()));
        assert!(matches!(&events[1], ChatEvent::ToolCall(c) if c.name == "read" && c.arguments["a"] == 1));
        assert_eq!(events.last(), Some(&ChatEvent::Done));
    }

    #[test]
    fn ollama_lines_split_across_chunks() {
        let mut d = StreamDecoder::new(ProviderKind::Ollama);
        let mut events = d.feed(b"{\"message\":{\"content\":\"a\"},\"done\":fa");
        events.extend(d.feed(b"lse}\n{\"message\":{\"content\":\"b\"},\"done\":true}\n"));
        assert_eq!(events[0], ChatEvent::Text("a".into()));
        assert_eq!(events[1], ChatEvent::Text("b".into()));
        assert_eq!(events[2], ChatEvent::Done);
    }

    #[test]
    fn anthropic_tool_use() {
        let mut d = StreamDecoder::new(ProviderKind::Anthropic);
        let mut events = d.feed(b"data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"nav\"}}\n");
        events.extend(d.feed(b"data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"u\\\":2}\"}}\n"));
        events.extend(d.feed(b"data: {\"type\":\"content_block_stop\",\"index\":1}\n"));
        assert!(matches!(&events[0], ChatEvent::ToolCall(c) if c.id == "t" && c.arguments["u"] == 2));
    }
}
