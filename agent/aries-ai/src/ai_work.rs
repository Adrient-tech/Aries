// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Settings-side methods of [`Ai`]: key tests, local servers, MCP server
//! list, and accessors for the audit log, usage, policy and workspace.

use aries_ai_catalog::{ProviderConfig, ProviderKind};
use aries_ai_credentials::Secret;
use serde_json::Value;

use crate::{
    Ai, AiError, AuditLog, CancelFlag, McpCheck, McpFault, McpServer, McpTransport, ToolPolicy, UsageStore,
    Workspace,
};

impl Ai {
    /// The provider as it is called now: the custom endpoint (`compatible`)
    /// works without a key so local servers (llama.cpp, Ollama's /v1) need none.
    pub(crate) fn call_provider(&self, id: &str) -> Result<(ProviderConfig, Option<Secret>), AiError> {
        let mut provider = self.provider(id)?;
        let key = self.key_for(id)?;
        if key.is_none() && provider.id == "compatible" {
            provider.key_name = None;
        }
        Ok((provider, key))
    }

    /// True when the provider needs a key and none is saved.
    pub fn key_required(&self, provider_id: &str) -> bool {
        match self.provider(provider_id) {
            Ok(provider) => {
                provider.key_name.is_some() && provider.id != "compatible" && !self.has_api_key(provider_id)
            }
            Err(_) => true,
        }
    }

    /// The agent's files: preferences, memory, skills.
    pub fn work(&self) -> &Workspace {
        &self.work
    }

    /// The audit log of tool calls.
    pub fn audit(&self) -> &AuditLog {
        &self.audit
    }

    /// Token and cost totals.
    pub fn usage(&self) -> &UsageStore {
        &self.usage
    }

    /// Per-tool Allow / Ask / Deny rules.
    pub fn policy(&self) -> &ToolPolicy {
        &self.policy
    }

    /// `missing`, `set`, `valid` or `invalid` (after "Test key").
    pub fn key_state(&self, provider_id: &str) -> &'static str {
        if !self.has_api_key(provider_id) {
            return "missing";
        }
        match self.key_tests.lock().get(provider_id) {
            Some(true) => "valid",
            Some(false) => "invalid",
            None => "set",
        }
    }

    /// Asks the provider for its model list with the saved key; returns how
    /// many models it listed. The result is remembered for [`key_state`](Self::key_state).
    pub async fn test_api_key(&self, provider_id: &str) -> Result<usize, AiError> {
        let (provider, key) = self.call_provider(provider_id)?;
        let result =
            aries_ai_runtime::list_models(&self.client, &provider, key.as_ref(), &CancelFlag::new()).await;
        self.key_tests.lock().insert(provider_id.to_owned(), result.is_ok());
        result.map(|ids| ids.len()).map_err(AiError::from)
    }

    /// Looks for model servers on this computer: `(kind, base, model count)`
    /// where kind is `ollama` or `lm_studio` (any OpenAI-compatible server,
    /// including llama.cpp's server).
    pub async fn local_servers(&self) -> Vec<(&'static str, String, usize)> {
        let probes: [(&'static str, &str, ProviderKind); 3] = [
            ("ollama", "http://127.0.0.1:11434", ProviderKind::Ollama),
            ("lm_studio", "http://127.0.0.1:1234", ProviderKind::OpenAiCompatible),
            ("lm_studio", "http://127.0.0.1:8080", ProviderKind::OpenAiCompatible),
        ];
        let mut out = Vec::new();
        for (kind, base, wire) in probes {
            let provider = ProviderConfig {
                id: "probe".to_owned(),
                label: "probe".to_owned(),
                kind: wire,
                base_url: if wire == ProviderKind::Ollama { base.to_owned() } else { format!("{base}/v1") },
                key_name: None,
                default_model: "x".to_owned(),
            };
            if let Ok(ids) =
                aries_ai_runtime::list_models(&self.client, &provider, None, &CancelFlag::new()).await
            {
                out.push((kind, base.to_owned(), ids.len()));
            }
        }
        out
    }

    // ------------------------------------------------------ MCP servers

    fn secret_name(server: &str, account: &str) -> String {
        format!("mcp-{server}-{}", account.to_ascii_lowercase().replace(['_', ' '], "-"))
    }

    /// The saved servers as the upstream UI's `WorkServerV1` JSON.
    pub fn server_configs(&self) -> Vec<Value> {
        self.work.pref("servers").as_array().cloned().unwrap_or_default()
    }

    /// Names of the secrets stored for a server (`bearer`, `env.NAME`).
    pub fn server_secrets(&self, server: &Value) -> Vec<String> {
        let id = server.get("id").and_then(Value::as_str).unwrap_or("");
        let mut out = Vec::new();
        let transport = server.get("transport").cloned().unwrap_or(Value::Null);
        if transport.get("auth").and_then(Value::as_str) == Some("bearer")
            && self.store.get(&Self::secret_name(id, "bearer")).ok().flatten().is_some()
        {
            out.push("bearer".to_owned());
        }
        for env in transport.get("env").and_then(Value::as_array).into_iter().flatten() {
            let name = env.get("name").and_then(Value::as_str).unwrap_or("");
            if env.get("secret").and_then(Value::as_bool) == Some(true)
                && self.store.get(&Self::secret_name(id, &format!("env.{name}"))).ok().flatten().is_some()
            {
                out.push(format!("env.{name}"));
            }
        }
        out
    }

    /// Builds a runnable server from its JSON; `overrides` are secrets typed
    /// in Settings that are not saved yet.
    pub fn build_server(&self, server: &Value, overrides: &[(String, String)]) -> Result<McpServer, String> {
        let id = server.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        let valid_id = !id.is_empty()
            && id.len() <= 32
            && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !valid_id {
            return Err("invalid id".into());
        }
        let secret = |account: &str| -> Option<String> {
            overrides
                .iter()
                .find(|(name, _)| name == account)
                .map(|(_, value)| value.clone())
                .or_else(|| {
                    self.store
                        .get(&Self::secret_name(&id, account))
                        .ok()
                        .flatten()
                        .map(|s| s.expose().to_owned())
                })
        };
        let transport = server.get("transport").ok_or("missing transport")?;
        let transport = match transport.get("kind").and_then(Value::as_str) {
            Some("stdio") => {
                let command = transport.get("command").and_then(Value::as_str).unwrap_or("").trim().to_owned();
                if command.is_empty() || command.chars().any(|c| c.is_control()) {
                    return Err("invalid command".into());
                }
                let args = transport
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(|a| a.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default();
                let mut env = Vec::new();
                for item in transport.get("env").and_then(Value::as_array).into_iter().flatten() {
                    let Some(name) = item.get("name").and_then(Value::as_str) else { continue };
                    let value = if item.get("secret").and_then(Value::as_bool) == Some(true) {
                        secret(&format!("env.{name}"))
                    } else {
                        item.get("value").and_then(Value::as_str).map(str::to_owned)
                    };
                    if let Some(value) = value {
                        env.push((name.to_owned(), value));
                    }
                }
                McpTransport::Stdio { command, args, env }
            }
            Some("http") => {
                let url = transport.get("url").and_then(Value::as_str).unwrap_or("").to_owned();
                aries_ai_catalog::validate_base_url(&url).map_err(|e| e.to_string())?;
                let bearer = if transport.get("auth").and_then(Value::as_str) == Some("bearer") {
                    secret("bearer")
                } else {
                    None
                };
                McpTransport::Http { url, bearer }
            }
            _ => return Err("unknown transport".into()),
        };
        Ok(McpServer {
            name: server.get("name").and_then(Value::as_str).unwrap_or(&id).to_owned(),
            enabled: server.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            id,
            transport,
        })
    }

    /// Every saved server that can be built.
    pub fn mcp_servers(&self) -> Vec<McpServer> {
        self.server_configs().iter().filter_map(|s| self.build_server(s, &[]).ok()).collect()
    }

    /// Saves (adds or replaces) a server and its new secrets. Secret values
    /// go to the key store, never to the JSON file.
    pub fn save_server(
        &self,
        server: &Value,
        secrets: &[(String, String)],
        previous: Option<&str>,
    ) -> Result<(), String> {
        let stored = self.build_server(server, secrets)?;
        let mut clean = server.clone();
        if let Some(env) = clean.pointer_mut("/transport/env").and_then(Value::as_array_mut) {
            for item in env {
                if item.get("secret").and_then(Value::as_bool) == Some(true) {
                    item["value"] = Value::Null;
                }
            }
        }
        for (account, value) in secrets {
            if value.is_empty() {
                continue;
            }
            let secret = Secret::new(value).map_err(|e| e.to_string())?;
            self.store.set(&Self::secret_name(&stored.id, account), &secret).map_err(|e| e.to_string())?;
        }
        let mut list = self.server_configs();
        if let Some(old) = previous.filter(|old| *old != stored.id) {
            list.retain(|s| s.get("id").and_then(Value::as_str) != Some(old));
        }
        match list.iter().position(|s| s.get("id").and_then(Value::as_str) == Some(stored.id.as_str())) {
            Some(index) => list[index] = clean,
            None => list.push(clean),
        }
        self.work.set_pref("servers", Value::Array(list));
        Ok(())
    }

    /// Removes a server and its stored secrets, and ends its session.
    pub async fn remove_server(&self, id: &str) {
        let all = self.server_configs();
        if let Some(gone) = all.iter().find(|s| s.get("id").and_then(Value::as_str) == Some(id)) {
            for account in self.server_secrets(gone) {
                let _ = self.store.delete(&Self::secret_name(id, &account));
            }
        }
        let kept: Vec<Value> =
            all.into_iter().filter(|s| s.get("id").and_then(Value::as_str) != Some(id)).collect();
        self.work.set_pref("servers", Value::Array(kept));
        self.mcp.forget(id).await;
    }

    /// Connects to a server (saved or still a draft) and lists its tools.
    pub async fn check_server(&self, server: &McpServer) -> Result<McpCheck, McpFault> {
        self.mcp.forget(&server.id).await;
        self.mcp.check(server).await
    }

    // ------------------------------------------------ named secrets

    /// Saves a named secret (for example the decision key).
    pub fn set_named_secret(&self, name: &str, value: &str) -> Result<(), AiError> {
        self.store.set(name, &Secret::new(value)?)?;
        Ok(())
    }

    /// True when a named secret is saved.
    pub fn has_named_secret(&self, name: &str) -> bool {
        self.store.get(name).ok().flatten().is_some()
    }

    /// Deletes a named secret.
    pub fn clear_named_secret(&self, name: &str) -> Result<(), AiError> {
        self.store.delete(name)?;
        Ok(())
    }
}
