// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Model provider catalog for the Aries AI panel.
//!
//! Role matches `agent-model-catalog` (the upstream UI, MPL-2.0): a fixed list
//! of known providers and models with no I/O. the upstream UI's catalog pinned two
//! vendor models with pricing settlement; Aries lets the user pick any
//! OpenAI-compatible, Anthropic or Ollama endpoint, so the catalog holds
//! editable provider settings and suggested model ids only.

use serde::{Deserialize, Serialize};

/// Wire protocol a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// `POST {base}/chat/completions` (OpenAI and most compatible servers).
    OpenAiCompatible,
    /// `POST {base}/v1/messages`.
    Anthropic,
    /// `POST {base}/api/chat` on a local Ollama server.
    Ollama,
}

/// One configured provider. Holds no secret: `key_name` points into the
/// credential store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Stable id, also used as the default key name (`a-z0-9._-`).
    pub id: String,
    /// Name shown in the panel.
    pub label: String,
    /// Wire protocol.
    pub kind: ProviderKind,
    /// Server root, no trailing slash (for OpenAI-compatible: includes `/v1`).
    pub base_url: String,
    /// Credential-store name of the API key; `None` for keyless servers.
    pub key_name: Option<String>,
    /// Model used when the user has not picked one.
    pub default_model: String,
}

/// A model a provider offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    /// Provider that serves it.
    pub provider_id: String,
    /// Id sent on the wire.
    pub id: String,
}

/// Why a provider setting was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogError(pub &'static str);

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for CatalogError {}

/// Providers offered out of the box.
pub fn builtin_providers() -> Vec<ProviderConfig> {
    vec![
        ProviderConfig {
            id: "openai".into(),
            label: "OpenAI".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://api.openai.com/v1".into(),
            key_name: Some("openai".into()),
            default_model: "gpt-4o-mini".into(),
        },
        ProviderConfig {
            id: "anthropic".into(),
            label: "Anthropic".into(),
            kind: ProviderKind::Anthropic,
            base_url: "https://api.anthropic.com".into(),
            key_name: Some("anthropic".into()),
            default_model: "claude-sonnet-4-5".into(),
        },
        ProviderConfig {
            id: "ollama".into(),
            label: "Ollama (local)".into(),
            kind: ProviderKind::Ollama,
            base_url: "http://127.0.0.1:11434".into(),
            key_name: None,
            default_model: "llama3.2".into(),
        },
        ProviderConfig {
            id: "llamacpp".into(),
            label: "llama.cpp (local)".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:8080/v1".into(),
            key_name: None,
            default_model: "default".into(),
        },
        ProviderConfig {
            id: "lmstudio".into(),
            label: "LM Studio (local)".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:1234/v1".into(),
            key_name: None,
            default_model: "local-model".into(),
        },
        hosted("google", "Google Gemini", "https://generativelanguage.googleapis.com/v1beta/openai", "gemini-2.5-flash"),
        hosted("deepseek", "DeepSeek", "https://api.deepseek.com/v1", "deepseek-chat"),
        hosted("openrouter", "OpenRouter", "https://openrouter.ai/api/v1", "openai/gpt-4o-mini"),
        hosted("xai", "xAI", "https://api.x.ai/v1", "grok-3-mini"),
        hosted("mistral", "Mistral", "https://api.mistral.ai/v1", "mistral-small-latest"),
        hosted("groq", "Groq", "https://api.groq.com/openai/v1", "llama-3.3-70b-versatile"),
        hosted("cerebras", "Cerebras", "https://api.cerebras.ai/v1", "llama-3.3-70b"),
        // Any OpenAI-compatible server the person points Aries at (Settings > AI > endpoint).
        hosted("compatible", "Custom (OpenAI-compatible)", "http://127.0.0.1:8000/v1", "default"),
    ]
}

/// An OpenAI-compatible provider whose key is stored under its own id.
fn hosted(id: &str, label: &str, base_url: &str, default_model: &str) -> ProviderConfig {
    ProviderConfig {
        id: id.into(),
        label: label.into(),
        kind: ProviderKind::OpenAiCompatible,
        base_url: base_url.into(),
        key_name: Some(id.into()),
        default_model: default_model.into(),
    }
}

/// Suggested models shown before the live list is fetched.
pub fn suggested_models(provider: &ProviderConfig) -> Vec<ModelInfo> {
    let ids: &[&str] = match provider.id.as_str() {
        "openai" => &["gpt-4o-mini", "gpt-4o"],
        "anthropic" => &["claude-sonnet-4-5", "claude-haiku-4-5"],
        "google" => &["gemini-2.5-flash", "gemini-2.5-pro"],
        "deepseek" => &["deepseek-chat", "deepseek-reasoner"],
        "mistral" => &["mistral-small-latest", "mistral-large-latest"],
        "groq" => &["llama-3.3-70b-versatile"],
        _ => &[],
    };
    let mut out: Vec<ModelInfo> = ids
        .iter()
        .map(|id| ModelInfo { provider_id: provider.id.clone(), id: (*id).to_owned() })
        .collect();
    if !out.iter().any(|m| m.id == provider.default_model) {
        out.insert(
            0,
            ModelInfo { provider_id: provider.id.clone(), id: provider.default_model.clone() },
        );
    }
    out
}

/// Accepts `https://host[:port][/path]`, or `http://` only for loopback
/// hosts (local Ollama and similar). Rejects user-info and whitespace so a
/// key cannot be sent to a surprising host or in clear text over the network.
pub fn validate_base_url(url: &str) -> Result<(), CatalogError> {
    if url.len() > 512 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CatalogError("address has invalid characters"));
    }
    let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(CatalogError("address must start with https:// or http://"));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(CatalogError("address needs a host and no user name"));
    }
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        // IPv6 literal: [::1]:port
        stripped.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err(CatalogError("address needs a host"));
    }
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "::1");
    if !secure && !loopback {
        return Err(CatalogError("plain http is only allowed for localhost"));
    }
    Ok(())
}

/// Checks a whole provider entry.
pub fn validate_provider(provider: &ProviderConfig) -> Result<(), CatalogError> {
    validate_base_url(&provider.base_url)?;
    if provider.id.is_empty()
        || provider.id.len() > 64
        || !provider
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    {
        return Err(CatalogError("provider id must be a-z 0-9 . _ -"));
    }
    if provider.default_model.trim().is_empty() {
        return Err(CatalogError("provider needs a default model"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_rules() {
        assert!(validate_base_url("https://api.openai.com/v1").is_ok());
        assert!(validate_base_url("http://127.0.0.1:11434").is_ok());
        assert!(validate_base_url("http://[::1]:11434").is_ok());
        assert!(validate_base_url("http://example.com").is_err());
        assert!(validate_base_url("https://user@example.com").is_err());
        assert!(validate_base_url("ftp://example.com").is_err());
    }

    #[test]
    fn builtins_are_valid() {
        for p in builtin_providers() {
            assert!(validate_provider(&p).is_ok(), "{}", p.id);
        }
    }
}
