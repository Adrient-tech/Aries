//! Page commands for the AI agent: Settings > AI (models, provider keys,
//! connections, skills, memory, site access) and, in `ai/assist.rs`, page
//! assist and page styles. Also a few Aries commands for the audit log,
//! usage and tool policy (`ai_*`).
//!
//! Handlers run on page-server threads. They talk to the agent service
//! through [`crate::ai_backend`]; async work runs on the agent thread.
//! The command shapes are listed in `.agents/design/page-commands.md`.

// The page server shares state across threads with plain std locks.
#![allow(clippy::disallowed_types, clippy::disallowed_methods)]

mod assist;

use std::{sync::Arc, time::Duration};

use aries_ai::{Ai, McpFault, MemoryRefusal, SkillFault, Verdict};
use serde_json::{Value, json};

use super::Answer;
use crate::ai_backend;

type Reply = Result<Value, String>;

/// Page provider names (the settings UI) and the agent's provider ids.
const PROVIDERS: [(&str, &str); 10] = [
    ("open_ai", "openai"),
    ("anthropic", "anthropic"),
    ("google", "google"),
    ("deep_seek", "deepseek"),
    ("open_router", "openrouter"),
    ("xai", "xai"),
    ("mistral", "mistral"),
    ("groq", "groq"),
    ("cerebras", "cerebras"),
    ("compatible", "compatible"),
];

/// Local servers the agent can talk to; the page lists them under `compatible`.
const LOCAL_IDS: [&str; 3] = ["ollama", "llamacpp", "lmstudio"];

/// Sites where "always use my session" is refused.
const SENSITIVE: [&str; 12] = [
    "paypal.com", "chase.com", "bankofamerica.com", "wellsfargo.com", "1password.com", "lastpass.com",
    "bitwarden.com", "irs.gov", "healthcare.gov", "mychart.com", "stripe.com", "coinbase.com",
];

fn agent_id(page_name: &str) -> Option<&'static str> {
    PROVIDERS.iter().find(|(page, _)| *page == page_name).map(|(_, id)| *id)
}

fn page_name(agent: &str) -> &'static str {
    PROVIDERS
        .iter()
        .find(|(_, id)| *id == agent)
        .map_or("compatible", |(page, _)| page)
}

fn text<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

fn profile(args: &Value) -> String {
    text(args, "expectedProfile").to_owned()
}

fn ai() -> Result<Arc<Ai>, String> {
    ai_backend::ai().ok_or_else(|| "the Aries agent is not running".to_owned())
}

fn changed(name: &str, profile: &str) {
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit(name, json!({ "profile": profile }));
    }
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    if let Some(answer) = assist::handle(command, args) {
        return Some(answer);
    }
    let reply: Reply = match command {
        "work_models" => models_reply(&profile(args), None),
        "work_models_ready" => models_ready(args),
        "work_choose_model" => choose_model(args),
        "work_set_model_effort" => set_effort(args),
        "work_set_model_endpoint" => set_endpoint(args),
        "work_set_provider_key" => set_provider_key(args),
        "work_clear_provider_key" => clear_provider_key(args),
        "work_test_provider_key" => test_provider_key(args),
        "work_more_models" => more_models(args),
        "work_local_servers" => local_servers(),
        "work_connections" => connections(args),
        "work_save_connection" => save_connection(args),
        "work_remove_connection" => remove_connection(args),
        "work_preview_connection" => check_connection(args, true),
        "work_check_connection" => check_connection(args, false),
        "work_sign_in_connection" => check_connection(args, false),
        "work_cancel_connection_sign_in" => Ok(json!(true)),
        "work_skills" => skills(args, None, None),
        "work_skill_text" => skill_text(args),
        "work_change_skill" => change_skill(args),
        "work_memories" => memories(args, None, None),
        "work_change_memory" => change_memory(args),
        "work_decision_preference" => decision(args, None),
        "work_set_decision_preference" => set_decision_choice(args),
        "work_set_decision_key" => set_decision_key(args),
        "work_clear_decision_key" => clear_decision_key(args),
        "work_sites" => sites(args, None),
        "work_set_site" => set_site(args),
        "work_screenshot_sites" => screenshot_sites(args, None),
        "work_set_screenshot_site" => set_screenshot_site(args),
        "work_clear_website_data" => clear_website_data(args),
        "work_running" => Ok(json!(false)),
        "work_activity" => Ok(json!({"version": 1, "profile": profile(args), "work": args.get("work").cloned().unwrap_or(Value::Null),
            "signals": [], "pages": [], "error": null})),
        // Human handoff: Aries has no background Work runs that stop for a
        // person, so there are never pages waiting. The answers are honest.
        "work_human_pages" => Ok(human(args, true)),
        "work_human_check" | "work_human_continue" | "work_human_extend" | "work_human_present"
        | "work_human_release" => Ok(human(args, false)),
        // Aries commands: audit log, usage, tool policy.
        "ai_audit" => audit(args),
        "ai_audit_clear" => ai().map(|ai| {
            ai.audit().clear();
            json!(true)
        }),
        "ai_usage" => ai().map(|ai| ai.usage().snapshot()),
        "ai_usage_reset" => ai().map(|ai| {
            ai.usage().reset();
            json!(true)
        }),
        "ai_tool_policy" => tool_policy(),
        "ai_set_tool_policy" => set_tool_policy(args),
        _ => return None,
    };
    Some(reply)
}

fn human(args: &Value, list: bool) -> Value {
    let _ = list;
    json!({"version": 1, "profile": profile(args), "work": args.get("work").cloned().unwrap_or(Value::Null),
        "accepted": false, "pages": [], "error": "not_found"})
}

// ------------------------------------------------------------------ models

fn entry(provider_id: &str, model: &str, recommended: bool) -> Value {
    let (page, wire) = if LOCAL_IDS.contains(&provider_id) {
        ("compatible", "chat_completions")
    } else if provider_id == "anthropic" {
        ("anthropic", "anthropic_messages")
    } else if provider_id == "google" {
        ("google", "gemini")
    } else {
        (page_name(provider_id), "chat_completions")
    };
    json!({
        "id": format!("{provider_id}/{model}"),
        "model": {"provider": page, "wire": wire, "model": model},
        "display_name": model,
        "roles": ["lead", "page", "light"],
        "recommended": recommended,
        "context_window": 128_000,
        "max_output": 8_192,
        "supports": {"tools": true, "vision": false, "prompt_cache": false, "reasoning": false, "native_search": false},
    })
}

/// Models of every provider that can be used now.
fn entries(ai: &Ai) -> Vec<Value> {
    let settings = ai.settings();
    let mut out = Vec::new();
    for provider in &settings.providers {
        if ai.key_required(&provider.id) {
            continue;
        }
        let mut ids = vec![provider.default_model.clone()];
        for model in aries_ai::catalog::suggested_models(provider) {
            if !ids.contains(&model.id) {
                ids.push(model.id);
            }
        }
        for (index, id) in ids.iter().enumerate() {
            out.push(entry(&provider.id, id, index == 0));
        }
    }
    out
}

fn fault_of(error: &str) -> &'static str {
    let lower = error.to_lowercase();
    if lower.contains("401") || lower.contains("403") || lower.contains("api key") || lower.contains("invalid") {
        "key_refused"
    } else if lower.contains("429") {
        "rate_limited"
    } else if lower.contains("402") || lower.contains("billing") || lower.contains("quota") {
        "billing"
    } else if lower.contains("5") && lower.contains("provider error 5") {
        "provider_down"
    } else if lower.contains("network") {
        "unreachable"
    } else {
        "request"
    }
}

fn models_reply(profile: &str, fault: Option<&str>) -> Reply {
    let ai = ai()?;
    let all = entries(&ai);
    let settings = ai.settings();
    let active = format!("{}/{}", settings.active_provider, {
        if settings.active_model.is_empty() {
            settings
                .providers
                .iter()
                .find(|p| p.id == settings.active_provider)
                .map(|p| p.default_model.clone())
                .unwrap_or_default()
        } else {
            settings.active_model.clone()
        }
    });
    let chosen = ai.work().pref("chosen");
    let pick = |role: &str| chosen.get(role).and_then(Value::as_str).map(str::to_owned);
    let exists = |id: &str| all.iter().any(|e| e.get("id").and_then(Value::as_str) == Some(id));
    let first = all.first().and_then(|e| e.get("id")).and_then(Value::as_str).map(str::to_owned);
    let lead = pick("lead").filter(|id| exists(id)).or_else(|| Some(active.clone()).filter(|id| exists(id))).or(first);
    let effective_role = |role: &str| pick(role).filter(|id| exists(id)).or_else(|| lead.clone());
    let providers: Vec<Value> = PROVIDERS
        .iter()
        .map(|(page, id)| {
            let base = if *page == "compatible" {
                ai.work().pref("endpoint")
            } else {
                Value::Null
            };
            json!({"provider": page, "key": ai.key_state(id), "fault": null, "base": base})
        })
        .collect();
    let effort = ai.work().pref("effort");
    Ok(json!({
        "version": 1,
        "profile": profile,
        "entries": all,
        "chosen": {"lead": pick("lead"), "page": pick("page"), "light": pick("light")},
        "effective": {"lead": lead.clone(), "page": effective_role("page"), "light": effective_role("light")},
        "providers": providers,
        "cloud": {"signed_in": false, "plan": null, "locked": [], "required": []},
        "fault": fault,
        "efforts": [],
        "effort": effort,
    }))
}

fn models_ready(args: &Value) -> Reply {
    let ai = ai()?;
    let ready = !entries(&ai).is_empty();
    Ok(json!({"version": 1, "profile": profile(args), "ready": ready,
        "missing_roles": if ready { json!([]) } else { json!(["lead"]) },
        "fault": if ready { Value::Null } else { json!("unavailable") }}))
}

fn choose_model(args: &Value) -> Reply {
    let ai = ai()?;
    let role = text(args, "role");
    let id = args.get("id").and_then(Value::as_str);
    let mut chosen = ai.work().pref("chosen");
    if !chosen.is_object() {
        chosen = json!({});
    }
    match id {
        Some(id) => chosen[role] = json!(id),
        None => {
            if let Some(map) = chosen.as_object_mut() {
                map.remove(role);
            }
        }
    }
    ai.work().set_pref("chosen", chosen);
    // The model that leads is the one the panel uses.
    if role == "lead" {
        if let Some(id) = id {
            ai_backend::choose_model(&ai, id);
        }
    }
    changed("aries:work-models-changed", &profile(args));
    models_reply(&profile(args), None)
}

fn set_effort(args: &Value) -> Reply {
    let ai = ai()?;
    let effort = args.get("effort").cloned().unwrap_or(Value::Null);
    ai.work().set_pref("effort", effort);
    changed("aries:work-models-changed", &profile(args));
    models_reply(&profile(args), None)
}

/// Accepts `https://host[/path]` or loopback `http://`; adds `/v1` when the
/// address has no path, so `http://localhost:11434` works for Ollama.
fn normal_endpoint(base: &str) -> Result<String, String> {
    let base = base.trim().trim_end_matches('/').to_owned();
    aries_ai::catalog::validate_base_url(&base).map_err(|e| e.to_string())?;
    let after_scheme = base.split_once("://").map_or("", |(_, rest)| rest);
    Ok(if after_scheme.contains('/') { base } else { format!("{base}/v1") })
}

fn set_endpoint(args: &Value) -> Reply {
    let ai = ai()?;
    let profile = profile(args);
    let mut settings = ai.settings();
    let base = args.get("base").and_then(Value::as_str).filter(|b| !b.trim().is_empty());
    let address = match base {
        Some(base) => match normal_endpoint(base) {
            Ok(address) => address,
            Err(_) => return models_reply(&profile, Some("invalid")),
        },
        None => "http://127.0.0.1:8000/v1".to_owned(),
    };
    if let Some(provider) = settings.providers.iter_mut().find(|p| p.id == "compatible") {
        provider.base_url = address.clone();
    }
    if ai.update_settings(settings).is_err() {
        return models_reply(&profile, Some("invalid"));
    }
    ai.work().set_pref("endpoint", if base.is_some() { json!(address) } else { Value::Null });
    ai_backend::persist_settings();
    changed("aries:work-models-changed", &profile);
    models_reply(&profile, None)
}

fn set_provider_key(args: &Value) -> Reply {
    let ai = ai()?;
    let profile = profile(args);
    let Some(id) = agent_id(text(args, "provider")) else {
        return models_reply(&profile, Some("invalid"));
    };
    let fault = ai.set_api_key(id, text(args, "key").trim()).err().map(|_| "keychain");
    changed("aries:work-models-changed", &profile);
    models_reply(&profile, fault)
}

fn clear_provider_key(args: &Value) -> Reply {
    let ai = ai()?;
    let profile = profile(args);
    let Some(id) = agent_id(text(args, "provider")) else {
        return models_reply(&profile, Some("invalid"));
    };
    let fault = ai.clear_api_key(id).err().map(|_| "keychain");
    changed("aries:work-models-changed", &profile);
    models_reply(&profile, fault)
}

fn test_provider_key(args: &Value) -> Reply {
    let ai = ai()?;
    let profile = profile(args);
    let Some(id) = agent_id(text(args, "provider")) else {
        return models_reply(&profile, Some("invalid"));
    };
    let id = id.to_owned();
    let outcome = ai_backend::block_on_agent(Duration::from_secs(40), move |ai| {
        Box::pin(async move { ai.test_api_key(&id).await.map_err(|e| e.to_string()) })
    });
    let fault = match outcome {
        Some(Ok(_)) => None,
        Some(Err(error)) => Some(fault_of(&error)),
        None => Some("unreachable"),
    };
    changed("aries:work-models-changed", &profile);
    models_reply(&profile, fault)
}

fn more_models(args: &Value) -> Reply {
    let provider = text(args, "provider").to_owned();
    let Some(id) = agent_id(&provider) else {
        return Ok(json!({"provider": provider, "entries": [], "fault": "invalid"}));
    };
    let id = id.to_owned();
    let list = ai_backend::block_on_agent(Duration::from_secs(40), move |ai| {
        Box::pin(async move { ai.list_models(&id, &aries_ai::CancelFlag::new()).await })
    });
    Ok(match list {
        Some(models) => {
            let list: Vec<Value> = models
                .iter()
                .enumerate()
                .map(|(index, model)| entry(&model.provider_id, &model.id, index == 0))
                .collect();
            json!({"provider": provider, "entries": list, "fault": null})
        }
        None => json!({"provider": provider, "entries": [], "fault": "unreachable"}),
    })
}

fn local_servers() -> Reply {
    let found = ai_backend::block_on_agent(Duration::from_secs(30), |ai| {
        Box::pin(async move { ai.local_servers().await })
    })
    .unwrap_or_default();
    Ok(Value::Array(
        found
            .into_iter()
            .map(|(kind, base, models)| json!({"kind": kind, "base": base, "models": models}))
            .collect(),
    ))
}

// ------------------------------------------------------------- connections

/// Tools the person may have installed, as the page's "CLI" rows.
fn cli_rows() -> Vec<Value> {
    ["gh", "git", "codex", "claude"]
        .iter()
        .map(|id| {
            let output = std::process::Command::new(id)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output();
            match output {
                Ok(out) if out.status.success() => {
                    let version = String::from_utf8_lossy(&out.stdout).lines().next().map(str::to_owned);
                    let status = if *id == "git" { "ready" } else { "unknown" };
                    json!({"id": id, "status": status, "version": version, "path": null, "account": null})
                }
                _ => json!({"id": id, "status": "missing", "version": null, "path": null, "account": null}),
            }
        })
        .collect()
}

fn connections_reply(ai: &Ai, profile: &str, error: Option<&str>) -> Reply {
    let servers: Vec<Value> = ai
        .server_configs()
        .into_iter()
        .map(|server| {
            let secrets = ai.server_secrets(&server);
            json!({"server": server, "secrets": secrets, "signed_in": false})
        })
        .collect();
    Ok(json!({"version": 1, "profile": profile, "clis": cli_rows(), "servers": servers, "error": error}))
}

fn connections(args: &Value) -> Reply {
    let ai = ai()?;
    connections_reply(&ai, &profile(args), None)
}

fn draft_secrets(draft: &Value) -> Vec<(String, String)> {
    draft
        .get("secrets")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|s| {
                    Some((s.get("account")?.as_str()?.to_owned(), s.get("value")?.as_str()?.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn save_connection(args: &Value) -> Reply {
    let ai = ai()?;
    let profile = profile(args);
    let draft = args.get("draft").cloned().unwrap_or(Value::Null);
    let server = draft.get("server").cloned().unwrap_or(Value::Null);
    let previous = draft.get("previous").and_then(Value::as_str).map(str::to_owned);
    let saved = ai.save_server(&server, &draft_secrets(&draft), previous.as_deref());
    if saved.is_ok() {
        if let Some(old) = previous.filter(|old| Some(old.as_str()) != server.get("id").and_then(Value::as_str)) {
            let _ = ai_backend::block_on_agent(Duration::from_secs(5), move |ai| {
                Box::pin(async move { ai.remove_server(&old).await })
            });
        }
    }
    connections_reply(&ai, &profile, saved.err().map(|_| "invalid").as_deref())
}

fn remove_connection(args: &Value) -> Reply {
    let ai = ai()?;
    let id = text(args, "id").to_owned();
    let _ = ai_backend::block_on_agent(Duration::from_secs(10), move |ai| {
        Box::pin(async move { ai.remove_server(&id).await })
    });
    connections_reply(&ai, &profile(args), None)
}

/// Starts a server (a saved one by id, or a draft from the form) and lists its tools.
fn check_connection(args: &Value, draft_mode: bool) -> Reply {
    let ai = ai()?;
    let profile = profile(args);
    let (server_json, overrides) = if draft_mode {
        let draft = args.get("draft").cloned().unwrap_or(Value::Null);
        (draft.get("server").cloned().unwrap_or(Value::Null), draft_secrets(&draft))
    } else {
        let id = text(args, "id");
        let found = ai
            .server_configs()
            .into_iter()
            .find(|s| s.get("id").and_then(Value::as_str) == Some(id));
        (found.unwrap_or(Value::Null), Vec::new())
    };
    let id = server_json.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
    let result = |outcome: &str, name: Option<String>, tools: Vec<Value>, error: Option<&str>| {
        json!({"version": 1, "profile": profile, "id": id, "outcome": outcome,
            "server_name": name, "tools": tools, "error": error})
    };
    let server = match ai.build_server(&server_json, &overrides) {
        Ok(server) => server,
        Err(_) => return Ok(result("failed", None, vec![], Some("invalid"))),
    };
    let checked = ai_backend::block_on_agent(Duration::from_secs(60), move |ai| {
        Box::pin(async move { ai.check_server(&server).await })
    });
    Ok(match checked {
        Some(Ok(check)) => {
            let tools: Vec<Value> = check
                .tools
                .iter()
                .map(|tool| {
                    let key = format!("mcp:{id}:{}", tool.name);
                    let asks = ai.policy().verdict(&key, !tool.read_only) == Verdict::Ask;
                    json!({"name": tool.name, "title": null, "asks": asks})
                })
                .collect();
            result("ready", check.server_name, tools, None)
        }
        Some(Err(fault)) => result(
            match fault {
                McpFault::NotFound => "not_found",
                McpFault::Timeout => "timeout",
                McpFault::SignIn => "sign_in",
                McpFault::Failed => "failed",
            },
            None,
            vec![],
            None,
        ),
        None => result("timeout", None, vec![], None),
    })
}

// ------------------------------------------------------------------ skills

fn skill_reply(args: &Value, text: Option<String>, fault: Option<SkillFault>) -> Reply {
    let ai = ai()?;
    let rows: Vec<Value> = ai
        .work()
        .skills()
        .into_iter()
        .map(|s| {
            json!({"name": s.name, "description": s.description, "builtin": false, "customized": false,
                "enabled": s.enabled, "tools": s.tools, "role": s.role})
        })
        .collect();
    Ok(json!({"version": 1, "profile": profile(args), "skills": rows, "text": text,
        "fault": fault.map(SkillFault::as_str), "error": null}))
}

fn skills(args: &Value, text: Option<String>, fault: Option<SkillFault>) -> Reply {
    skill_reply(args, text, fault)
}

fn skill_text(args: &Value) -> Reply {
    match ai()?.work().skill_text(text(args, "name")) {
        Ok(body) => skill_reply(args, Some(body), None),
        Err(fault) => skill_reply(args, None, Some(fault)),
    }
}

fn change_skill(args: &Value) -> Reply {
    let ai = ai()?;
    let change = args.get("change").cloned().unwrap_or(Value::Null);
    let result = match change.get("kind").and_then(Value::as_str) {
        Some("save") => ai.work().save_skill(
            change.get("previous").and_then(Value::as_str),
            text(&change, "text"),
        ),
        Some("delete") => ai.work().delete_skill(text(&change, "name")),
        Some("set_enabled") => ai.work().set_skill_enabled(
            text(&change, "name"),
            change.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        ),
        _ => Err(SkillFault::Name),
    };
    skill_reply(args, None, result.err())
}

// ------------------------------------------------------------------ memory

fn memories(args: &Value, refused: Option<MemoryRefusal>, error: Option<&str>) -> Reply {
    let ai = ai()?;
    let query = args.pointer("/query/query").and_then(Value::as_str);
    let list: Vec<Value> = ai
        .work()
        .memories(query)
        .into_iter()
        .map(|m| {
            json!({"id": m.id, "text": m.text, "kind": m.kind, "work": null, "execution": null,
                "source": if m.source.is_empty() { Value::Null } else { json!(m.source) },
                "created_ms": m.created_ms.to_string(),
                "used_ms": m.used_ms.map(|ms| ms.to_string())})
        })
        .collect();
    Ok(json!({"version": 1, "profile": profile(args), "memories": list,
        "refused": refused.map(MemoryRefusal::as_str), "error": error}))
}

fn change_memory(args: &Value) -> Reply {
    let ai = ai()?;
    let change = args.get("change").cloned().unwrap_or(Value::Null);
    let kind = change.get("memory").and_then(Value::as_str).unwrap_or("fact");
    let refused = match change.get("kind").and_then(Value::as_str) {
        Some("add") => ai.work().add_memory(text(&change, "text"), kind, "").err(),
        Some("edit") => ai.work().edit_memory(text(&change, "id"), text(&change, "text"), kind).err(),
        Some("forget") => {
            ai.work().forget_memory(text(&change, "id"));
            None
        }
        Some("forget_all") => {
            ai.work().forget_all_memories();
            None
        }
        _ => return memories(args, None, Some("invalid")),
    };
    memories(args, refused, None)
}

// ---------------------------------------------------------------- decision

const DECISION_KEY: &str = "decision-key";

fn decision(args: &Value, error: Option<&str>) -> Reply {
    let ai = ai()?;
    let choice = ai.work().pref("decision").as_str().unwrap_or("recommended").to_owned();
    let has_key = ai.has_named_secret(DECISION_KEY);
    // "Recommended" needs the decision key; without one Aries falls back to the standard flow.
    let effective = if choice == "recommended" && !has_key { "standard".to_owned() } else { choice.clone() };
    Ok(json!({"version": 1, "profile": profile(args), "choice": choice, "effective": effective,
        "typesafe_key_present": has_key, "error": error}))
}

fn set_decision_choice(args: &Value) -> Reply {
    let ai = ai()?;
    let choice = text(args, "choice");
    if !["recommended", "standard", "off"].contains(&choice) {
        return decision(args, Some("invalid"));
    }
    ai.work().set_pref("decision", json!(choice));
    changed("aries:work-decision-preference-changed", &profile(args));
    decision(args, None)
}

fn set_decision_key(args: &Value) -> Reply {
    let ai = ai()?;
    let error = ai.set_named_secret(DECISION_KEY, text(args, "secret").trim()).err().map(|_| "invalid");
    changed("aries:work-decision-preference-changed", &profile(args));
    decision(args, error)
}

fn clear_decision_key(args: &Value) -> Reply {
    let ai = ai()?;
    let error = ai.clear_named_secret(DECISION_KEY).err().map(|_| "unavailable");
    changed("aries:work-decision-preference-changed", &profile(args));
    decision(args, error)
}

// ----------------------------------------------------------- site access

fn is_sensitive(site: &str) -> bool {
    SENSITIVE.iter().any(|s| site == *s || site.ends_with(&format!(".{s}")))
}

fn sites(args: &Value, error: Option<&str>) -> Reply {
    let ai = ai()?;
    let stored = ai.work().pref("sites");
    let mut rows: Vec<Value> = stored
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(site, access)| {
                    json!({"site": site, "name": site, "access": access, "sensitive": is_sensitive(site)})
                })
                .collect()
        })
        .unwrap_or_default();
    rows.sort_by(|a, b| text(a, "site").cmp(text(b, "site")));
    Ok(json!({"version": 1, "profile": profile(args), "sites": rows, "error": error}))
}

fn set_site(args: &Value) -> Reply {
    let ai = ai()?;
    let change = args.get("change").cloned().unwrap_or(Value::Null);
    let site = text(&change, "site").trim().to_lowercase();
    let access = change.get("access").and_then(Value::as_str);
    if site.is_empty() || site.len() > 253 || site.chars().any(|c| c.is_whitespace() || c == '/') {
        return sites(args, Some("invalid"));
    }
    if access == Some("always") && is_sensitive(&site) {
        return sites(args, Some("invalid"));
    }
    if access.is_some_and(|a| !["always", "ask", "never"].contains(&a)) {
        return sites(args, Some("invalid"));
    }
    let mut stored = ai.work().pref("sites");
    if !stored.is_object() {
        stored = json!({});
    }
    match access {
        Some(access) => stored[&site] = json!(access),
        None => {
            if let Some(map) = stored.as_object_mut() {
                map.remove(&site);
            }
        }
    }
    ai.work().set_pref("sites", stored);
    ai.audit().record("policy", "site_access", &format!("{site}: {}", access.unwrap_or("cleared")), "allowed");
    sites(args, None)
}

fn screenshot_sites(args: &Value, error: Option<&str>) -> Reply {
    let ai = ai()?;
    let rows: Vec<Value> = ai
        .work()
        .pref("screenshot_sites")
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(|origin| json!({"origin": origin, "name": origin, "unconfirmed": false}))
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({"version": 1, "profile": profile(args), "sites": rows, "error": error}))
}

fn set_screenshot_site(args: &Value) -> Reply {
    let ai = ai()?;
    let change = args.get("change").cloned().unwrap_or(Value::Null);
    let origin = text(&change, "origin").trim().to_lowercase();
    let allow = change.get("allow").and_then(Value::as_bool).unwrap_or(false);
    let valid = (origin.starts_with("https://") || origin.starts_with("http://"))
        && !origin.chars().any(|c| c.is_whitespace());
    if !valid {
        return screenshot_sites(args, Some("invalid"));
    }
    let mut list: Vec<String> = ai
        .work()
        .pref("screenshot_sites")
        .as_array()
        .map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    list.retain(|o| *o != origin);
    if allow {
        list.push(origin);
    }
    list.sort();
    ai.work().set_pref("screenshot_sites", json!(list));
    screenshot_sites(args, None)
}

/// Clears the standing answers about sites and screenshots. Cookies and
/// logins of web pages are cleared in Settings > Privacy, not here.
fn clear_website_data(_args: &Value) -> Reply {
    let ai = ai()?;
    ai.work().set_pref("sites", Value::Null);
    ai.work().set_pref("screenshot_sites", Value::Null);
    Ok(json!(true))
}

// ------------------------------------------------------ audit, usage, policy

fn audit(args: &Value) -> Reply {
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(200).min(1000) as usize;
    Ok(json!({"entries": ai()?.audit().recent(limit)}))
}

fn tool_policy() -> Reply {
    let rules: Vec<Value> = ai()?
        .policy()
        .rules()
        .into_iter()
        .map(|(tool, verdict)| json!({"tool": tool, "rule": verdict.as_str()}))
        .collect();
    Ok(json!({"rules": rules}))
}

fn set_tool_policy(args: &Value) -> Reply {
    let ai = ai()?;
    let tool = text(args, "tool");
    if tool.is_empty() || tool.len() > 200 {
        return Err("invalid tool".into());
    }
    let rule = args.get("rule").and_then(Value::as_str).and_then(Verdict::parse);
    ai.policy().set(tool, rule);
    ai.audit().record("policy", tool, &format!("rule set to {}", rule.map_or("default", Verdict::as_str)), "allowed");
    tool_policy()
}
