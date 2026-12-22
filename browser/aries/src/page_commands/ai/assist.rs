//! Page assist (the AI side panel's conversation, per space) and page styles.
//!
//! A conversation lives here as the JSON snapshot the page expects, plus a
//! numbered event stream (`aries:page-assist-changed`). Each turn runs on the
//! agent thread through `ai_backend::start_turn`; its updates are turned
//! into events by a small thread per turn. Page actions the model proposes
//! appear as a "steps" block waiting for the person (`page_assist_decide`).
//!
//! Not done: picking elements on a page (`page_assist_pick*` answer
//! "unsupported"), cite marks, "Continue in Work", and the "redesign"
//! suggestion (needs a style-writing prompt). "darker" and "readable" make
//! fixed styles. Conversations are kept in memory until the browser closes.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};

use aries_ai::{CancelFlag, Conversation};
use serde_json::{Value, json};

use crate::{
    ai_backend,
    ai_panel::{AiUpdate, Approval},
    page_commands::Answer,
};

const PAGE_TIMEOUT: Duration = Duration::from_secs(4);
/// Largest number of conversations kept per run.
const MAX_SESSIONS: usize = 50;
/// Most styles one site keeps.
const MAX_STYLES: usize = 8;

struct Pending {
    reply: u64,
    block: usize,
    approval: Approval,
}

struct Session {
    id: String,
    space: String,
    title: Option<String>,
    messages: Vec<Value>,
    seq: u64,
    next_id: u64,
    conversation: Arc<tokio::sync::Mutex<Conversation>>,
    cancel: Option<CancelFlag>,
    pending: Vec<Pending>,
    updated_ms: u64,
}

#[derive(Default)]
struct State {
    sessions: Vec<Session>,
    current: HashMap<String, String>,
    counter: u64,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(|| Mutex::new(State::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn text<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

fn fault(reason: &str) -> Value {
    json!({ "reason": reason })
}

impl Session {
    fn snapshot(&self) -> Value {
        json!({"id": self.id, "title": self.title, "messages": self.messages, "seq": self.seq})
    }

    fn reply_mut(&mut self, id: u64) -> Option<&mut Value> {
        self.messages
            .iter_mut()
            .find(|m| m.get("kind").and_then(Value::as_str) == Some("reply") && m.get("id").and_then(Value::as_u64) == Some(id))
    }

    fn reply_state(&self, id: u64) -> Option<String> {
        self.messages
            .iter()
            .find(|m| m.get("kind").and_then(Value::as_str) == Some("reply") && m.get("id").and_then(Value::as_u64) == Some(id))
            .and_then(|m| m.get("state").and_then(Value::as_str).map(str::to_owned))
    }

    /// Applies one event to the snapshot, numbers it and sends it to the pages.
    fn push(&mut self, reply: u64, kind: Value) {
        self.seq += 1;
        self.updated_ms = now_ms();
        self.fold(reply, &kind);
        if let Some(pages) = crate::internal_pages::global() {
            pages.emit(
                "aries:page-assist-changed",
                json!({"space": self.space, "conversation": self.id, "reply": reply, "seq": self.seq, "kind": kind}),
            );
        }
    }

    /// Same folding rules the page applies, so snapshot and stream agree.
    fn fold(&mut self, reply: u64, kind: &Value) {
        let kind_type = text(kind, "type").to_owned();
        match kind_type.as_str() {
            "message" => {
                let message = kind.get("message").cloned().unwrap_or(Value::Null);
                let id = message.get("id").and_then(Value::as_u64);
                match self.messages.iter().position(|m| m.get("id").and_then(Value::as_u64) == id) {
                    Some(at) => self.messages[at] = message,
                    None => self.messages.push(message),
                }
            }
            "titled" => self.title = Some(text(kind, "title").to_owned()),
            _ => {
                let Some(found) = self.reply_mut(reply) else { return };
                match kind_type.as_str() {
                    "phase" => found["phase"] = kind.get("phase").cloned().unwrap_or(Value::Null),
                    "text" => {
                        let block = kind.get("block").and_then(Value::as_u64).unwrap_or(0) as usize;
                        if let Some(blocks) = found.get_mut("blocks").and_then(Value::as_array_mut) {
                            if block == blocks.len() {
                                blocks.push(json!({"kind": "text", "text": "", "cites": []}));
                            }
                            if let Some(entry) = blocks.get_mut(block) {
                                let joined = format!("{}{}", text(entry, "text"), text(kind, "delta"));
                                entry["text"] = json!(joined);
                            }
                        }
                    }
                    "block" => {
                        let block = kind.get("block").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let value = kind.get("value").cloned().unwrap_or(Value::Null);
                        if let Some(blocks) = found.get_mut("blocks").and_then(Value::as_array_mut) {
                            if block < blocks.len() {
                                blocks[block] = value;
                            } else if block == blocks.len() {
                                blocks.push(value);
                            }
                        }
                    }
                    "state" => found["state"] = kind.get("state").cloned().unwrap_or(Value::Null),
                    "done" => {
                        found["state"] = json!("done");
                        found["phase"] = Value::Null;
                        found["cost"] = kind.get("cost").cloned().unwrap_or(Value::Null);
                    }
                    "cost" => found["cost"] = kind.get("cost").cloned().unwrap_or(Value::Null),
                    "failed" => {
                        found["state"] = json!("failed");
                        found["phase"] = Value::Null;
                        found["fault"] = kind.get("fault").cloned().unwrap_or(Value::Null);
                    }
                    "cancelled" => {
                        found["state"] = json!("cancelled");
                        found["phase"] = Value::Null;
                    }
                    _ => {}
                }
            }
        }
    }

    fn busy(&self) -> bool {
        self.messages.iter().any(|m| {
            m.get("kind").and_then(Value::as_str) == Some("reply")
                && matches!(text(m, "state"), "working" | "waiting" | "paused")
        })
    }
}

fn new_session(state: &mut State, space: &str) -> String {
    state.counter += 1;
    let id = format!("c{}-{}", now_ms(), state.counter);
    state.sessions.push(Session {
        id: id.clone(),
        space: space.to_owned(),
        title: None,
        messages: Vec::new(),
        seq: 0,
        next_id: 1,
        conversation: Arc::new(tokio::sync::Mutex::new(Conversation::new())),
        cancel: None,
        pending: Vec::new(),
        updated_ms: now_ms(),
    });
    if state.sessions.len() > MAX_SESSIONS {
        // Drop the oldest finished conversation.
        if let Some(at) = state.sessions.iter().position(|s| !s.busy() && s.id != id) {
            state.sessions.remove(at);
        }
    }
    state.current.insert(space.to_owned(), id.clone());
    id
}

fn current_id(state: &mut State, space: &str) -> String {
    match state.current.get(space) {
        Some(id) if state.sessions.iter().any(|s| &s.id == id) => id.clone(),
        _ => new_session(state, space),
    }
}

fn invalidated(space: &str, conversation: &str) {
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit(
            "aries:page-assist-changed",
            json!({"space": space, "conversation": conversation, "reply": 0, "seq": 0, "kind": {"type": "invalidated"}}),
        );
    }
}

// ------------------------------------------------------------- page facts

struct PageFacts {
    url: String,
    title: String,
    selection: String,
}

fn read_page() -> Option<PageFacts> {
    let value = ai_backend::evaluate_active(
        "(() => ({ url: location.href, title: document.title || '', \
          selection: String(window.getSelection ? window.getSelection() : '').slice(0, 200) }))()",
        PAGE_TIMEOUT,
    )
    .ok()?;
    Some(PageFacts {
        url: text(&value, "url").to_owned(),
        title: text(&value, "title").chars().take(200).collect(),
        selection: text(&value, "selection").to_owned(),
    })
}

/// The host of a page address when it is a real website (not an internal page).
fn web_host(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_owned();
    if matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        return None;
    }
    Some(host)
}

/// Registrable site, roughly: the last two labels of the host.
fn site_of(host: &str) -> String {
    let labels: Vec<&str> = host.trim_start_matches("www.").split('.').collect();
    if labels.len() <= 2 {
        labels.join(".")
    } else {
        labels[labels.len() - 2..].join(".")
    }
}

fn active_model() -> Option<(String, String)> {
    let ai = ai_backend::ai()?;
    let settings = ai.settings();
    let provider = settings.providers.iter().find(|p| p.id == settings.active_provider)?;
    let model = if settings.active_model.is_empty() {
        provider.default_model.clone()
    } else {
        settings.active_model.clone()
    };
    Some((provider.id.clone(), model))
}

fn cost_json() -> Value {
    match active_model() {
        Some((provider, model)) if ["ollama", "llamacpp", "lmstudio"].contains(&provider.as_str()) => {
            json!({"kind": "local", "model": model})
        }
        Some((provider, model)) => json!({"kind": "byok", "model": model, "provider": provider, "usd": null}),
        None => Value::Null,
    }
}

fn model_fault(message: &str) -> Value {
    if message.starts_with("No API key") {
        return fault("no_model");
    }
    if message.contains("could not read the page") {
        return fault("unreadable");
    }
    let lower = message.to_lowercase();
    let why = if lower.contains("401") || lower.contains("403") {
        "key_refused"
    } else if lower.contains("429") {
        "rate_limited"
    } else if lower.contains("402") {
        "provider_credit"
    } else if lower.contains("provider error 5") {
        "provider_down"
    } else {
        "unreachable"
    };
    json!({"reason": "model", "fault": why, "retry_after_ms": null})
}

// ---------------------------------------------------------------- styles

fn styles_file() -> std::path::PathBuf {
    crate::settings::config_dir().join("page-styles.json")
}

fn read_styles() -> Value {
    std::fs::read_to_string(styles_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn write_styles(all: &Value) {
    let path = styles_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(body) = serde_json::to_string_pretty(all) {
        let temp = path.with_extension("tmp");
        if std::fs::write(&temp, body).is_ok() {
            let _ = std::fs::rename(temp, path);
        }
    }
}

/// Puts a style in the active page, or takes it out.
fn apply_style(id: &str, css: &str, on: bool) {
    let script = format!(
        "((id, css, on) => {{ const old = document.querySelector('style[data-aries-style=\"' + id + '\"]'); \
         if (old) old.remove(); if (on) {{ const e = document.createElement('style'); \
         e.setAttribute('data-aries-style', id); e.textContent = css; \
         (document.head || document.documentElement).appendChild(e); }} return true; }})({}, {}, {})",
        json!(id),
        json!(css),
        on
    );
    let _ = ai_backend::evaluate_active(&script, PAGE_TIMEOUT);
}

fn site_of_active() -> Option<String> {
    let page = read_page()?;
    web_host(&page.url).map(|host| site_of(&host))
}

fn style_rows(all: &Value, site: &str) -> Vec<Value> {
    all.get(site)
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|s| json!({"id": s["id"], "summary": s["summary"], "enabled": s["enabled"]}))
                .collect()
        })
        .unwrap_or_default()
}

fn styles_for_tab(tab: &str) -> Value {
    let site = site_of_active();
    let rows = site.as_deref().map(|s| style_rows(&read_styles(), s)).unwrap_or_default();
    json!({"version": 1, "tab": tab, "site": site, "styles": rows})
}

fn styles_all(profile: &str) -> Value {
    let all = read_styles();
    let mut sites: Vec<&String> = all.as_object().map(|m| m.keys().collect()).unwrap_or_default();
    sites.sort();
    let list: Vec<Value> = sites
        .into_iter()
        .filter(|site| !style_rows(&all, site).is_empty())
        .map(|site| json!({"site": site, "styles": style_rows(&all, site)}))
        .collect();
    json!({"version": 1, "profile": profile, "sites": list})
}

/// Changes one stored style; returns its CSS when it exists.
fn change_style(site: &str, id: &str, enabled: Option<bool>, remove: bool) -> Option<(String, bool)> {
    let mut all = read_styles();
    let list = all.get_mut(site)?.as_array_mut()?;
    let at = list.iter().position(|s| text(s, "id") == id)?;
    let css = text(&list[at], "css").to_owned();
    let now_on = if remove {
        list.remove(at);
        false
    } else {
        if let Some(on) = enabled {
            list[at]["enabled"] = json!(on);
        }
        list[at]["enabled"].as_bool().unwrap_or(false)
    };
    if all[site].as_array().is_some_and(Vec::is_empty) {
        if let Some(map) = all.as_object_mut() {
            map.remove(site);
        }
    }
    write_styles(&all);
    Some((css, now_on))
}

/// Stores a new style for a site; `None` when the site is full.
fn add_style(site: &str, summary: &str, css: &str) -> Option<String> {
    let mut all = read_styles();
    let list = all.as_object_mut()?.entry(site.to_owned()).or_insert_with(|| json!([]));
    let list = list.as_array_mut()?;
    if list.len() >= MAX_STYLES {
        return None;
    }
    let id = format!("s{}", now_ms());
    list.push(json!({"id": id, "summary": summary, "css": css, "enabled": true}));
    write_styles(&all);
    Some(id)
}

fn fixed_style(suggestion: &str) -> Option<(&'static str, &'static str)> {
    match suggestion {
        "darker" => Some((
            "Darker version of this site",
            "html { filter: invert(1) hue-rotate(180deg) !important; background: #fff !important; } \
             img, video, picture, canvas, svg image { filter: invert(1) hue-rotate(180deg) !important; }",
        )),
        "readable" => Some((
            "Larger, easier-to-read text",
            "body { font-size: 112% !important; line-height: 1.6 !important; } \
             p, li { max-width: 72ch; }",
        )),
        _ => None,
    }
}

fn suggestion_prompt(suggestion: &str) -> &'static str {
    match suggestion {
        "summarize" => "Summarize this page briefly.",
        "key_points" => "List the key points of this page.",
        "key_numbers" => "List the key numbers on this page and what they mean.",
        "catch" => "What is the catch? List the fine print, conditions and costs on this page.",
        "explain" => "Explain this page in plain language.",
        "steps" => "List the steps this page asks for.",
        "compare" => "Compare the options this page lists.",
        "picks" => "Pick the few items on this page worth opening and say why.",
        _ => "Summarize this page briefly.",
    }
}

// --------------------------------------------------------------- commands

pub fn handle(command: &str, args: &Value) -> Answer {
    let reply: Result<Value, String> = match command {
        "page_assist_status" => Ok(status(text(args, "space"), args.get("tab").and_then(Value::as_str))),
        "page_assist_ask" => Ok(ask(args.get("request").unwrap_or(&Value::Null))),
        "page_assist_stop" => Ok(json!(stop(text(args, "space")))),
        "page_assist_decide" => Ok(json!(decide(
            text(args, "conversation"),
            args.get("reply").and_then(Value::as_u64).unwrap_or(0),
            args.get("block").and_then(Value::as_u64).unwrap_or(0) as usize,
            text(args, "decision") == "approve",
        ))),
        "page_assist_new" => {
            let space = text(args, "space");
            let id = new_session(&mut state(), space);
            invalidated(space, &id);
            Ok(json!(true))
        }
        "page_assist_history" => Ok(history(text(args, "space"))),
        "page_assist_open" => {
            let (space, id) = (text(args, "space"), text(args, "conversation"));
            let mut st = state();
            let known = st.sessions.iter().any(|s| s.id == id);
            if known {
                st.current.insert(space.to_owned(), id.to_owned());
            }
            drop(st);
            if known {
                invalidated(space, id);
            }
            Ok(json!(known))
        }
        "page_assist_delete" => {
            let (space, id) = (text(args, "space"), text(args, "conversation"));
            let mut st = state();
            if let Some(at) = st.sessions.iter().position(|s| s.id == id) {
                if let Some(cancel) = &st.sessions[at].cancel {
                    cancel.cancel();
                }
                for pending in st.sessions[at].pending.drain(..) {
                    pending.approval.answer(false);
                }
                st.sessions.remove(at);
            }
            if st.current.get(space).is_some_and(|c| c == id) {
                st.current.remove(space);
            }
            drop(st);
            invalidated(space, id);
            Ok(json!(true))
        }
        "page_assist_close" | "page_assist_pick_cancel" | "page_assist_detach" | "page_assist_cite"
        | "page_assist_focus" | "page_assist_resume" => Ok(json!(true)),
        "page_assist_pick" => Ok(json!({"pick": null, "fault": fault("unsupported")})),
        "page_assist_continue" => Ok(json!({"work": null, "fault": fault("unsupported")})),
        "page_styles" => Ok(styles_for_tab(text(args, "tab"))),
        "page_style_toggle" => {
            if let Some(site) = site_of_active() {
                let on = args.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                if let Some((css, now_on)) = change_style(&site, text(args, "style"), Some(on), false) {
                    apply_style(text(args, "style"), &css, now_on);
                }
            }
            Ok(styles_for_tab(text(args, "tab")))
        }
        "page_style_remove" => {
            if let Some(site) = site_of_active() {
                if change_style(&site, text(args, "style"), None, true).is_some() {
                    apply_style(text(args, "style"), "", false);
                }
            }
            Ok(styles_for_tab(text(args, "tab")))
        }
        "page_styles_all" => Ok(styles_all(text(args, "profile"))),
        "page_style_toggle_for" => {
            let on = args.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            change_style(text(args, "site"), text(args, "style"), Some(on), false);
            // The open page picks the change up when it is of the same site.
            if site_of_active().as_deref() == Some(text(args, "site")) {
                let all = read_styles();
                if let Some(style) = all.get(text(args, "site")).and_then(Value::as_array).and_then(|l| {
                    l.iter().find(|s| text(s, "id") == text(args, "style")).cloned()
                }) {
                    apply_style(text(args, "style"), text(&style, "css"), on);
                }
            }
            Ok(styles_all(text(args, "profile")))
        }
        "page_style_remove_for" => {
            if change_style(text(args, "site"), text(args, "style"), None, true).is_some()
                && site_of_active().as_deref() == Some(text(args, "site"))
            {
                apply_style(text(args, "style"), "", false);
            }
            Ok(styles_all(text(args, "profile")))
        }
        _ => return None,
    };
    Some(reply)
}

fn status(space: &str, tab: Option<&str>) -> Value {
    let page = read_page();
    let host = page.as_ref().and_then(|p| web_host(&p.url));
    let ai = ai_backend::ai();
    let no_model = ai.as_ref().is_none_or(|ai| ai.key_required(&ai.settings().active_provider));
    let availability = if ai.is_none() {
        "unavailable"
    } else if no_model {
        "no_model"
    } else if host.is_none() {
        "not_web"
    } else {
        "ready"
    };
    let page_json = match (&page, &host) {
        (Some(page), Some(host)) => json!({"tab": tab.unwrap_or(""), "host": host, "title": page.title}),
        _ => Value::Null,
    };
    let selection = page.as_ref().map(|p| p.selection.clone()).filter(|s| !s.trim().is_empty());
    let styled = host.as_deref().is_some_and(|h| {
        read_styles()
            .get(site_of(h))
            .and_then(Value::as_array)
            .is_some_and(|l| l.iter().any(|s| s["enabled"].as_bool() == Some(true)))
    });
    let model = active_model().map(|(_, model)| {
        json!({"id": model, "name": model, "hosted": false,
            "effort": ai.as_ref().map(|a| a.work().pref("effort")).filter(|e| !e.is_null())})
    });
    let mut st = state();
    let id = current_id(&mut st, space);
    let conversation = st
        .sessions
        .iter()
        .find(|s| s.id == id)
        .map(Session::snapshot)
        .unwrap_or(Value::Null);
    json!({
        "version": 1, "space": space, "tab": tab, "availability": availability,
        "page": page_json, "model": model.unwrap_or(Value::Null),
        "suggestions": if availability == "ready" { json!(["summarize", "key_points", "explain", "darker", "readable"]) } else { json!([]) },
        "selection": selection, "can_pick": false, "styled": styled, "conversation": conversation,
    })
}

fn history(space: &str) -> Value {
    let st = state();
    let mut list: Vec<&Session> = st
        .sessions
        .iter()
        .filter(|s| s.space == space && !s.messages.is_empty())
        .collect();
    list.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
    let items: Vec<Value> = list
        .into_iter()
        .map(|s| json!({"id": s.id, "title": s.title.clone().unwrap_or_else(|| "New chat".into()),
            "space": s.space, "updated_ms": s.updated_ms}))
        .collect();
    json!({"version": 1, "conversations": items})
}

fn ask(request: &Value) -> Value {
    let space = text(request, "space").to_owned();
    let conversation = text(request, "conversation").to_owned();
    let suggestion = request.get("suggestion").and_then(Value::as_str).map(str::to_owned);
    let typed = text(request, "text").trim().to_owned();
    if (typed.is_empty() && suggestion.is_none()) || typed.chars().count() > 8_000 {
        return json!({"reply": null, "fault": fault("invalid")});
    }
    let Some(ai) = ai_backend::ai() else {
        return json!({"reply": null, "fault": fault("unavailable")});
    };
    if ai.key_required(&ai.settings().active_provider) {
        return json!({"reply": null, "fault": fault("no_model")});
    }
    let attachments = request.get("attachments").and_then(Value::as_array).cloned().unwrap_or_default();
    let page = read_page();
    let host = page.as_ref().and_then(|p| web_host(&p.url));
    let wants_page = !attachments.is_empty();
    if wants_page && host.is_none() {
        return json!({"reply": null, "fault": fault("not_web")});
    }
    let prompt = if typed.is_empty() {
        suggestion_prompt(suggestion.as_deref().unwrap_or("")).to_owned()
    } else {
        typed.clone()
    };

    let mut st = state();
    let Some(at) = st.sessions.iter().position(|s| s.id == conversation) else {
        return json!({"reply": null, "fault": fault("invalid")});
    };
    let session = &mut st.sessions[at];
    if session.busy() {
        return json!({"reply": null, "fault": fault("busy")});
    }
    let person_id = session.next_id;
    let reply_id = person_id + 1;
    session.next_id += 2;
    let first = session.messages.is_empty();
    let shown_attachments: Vec<Value> = attachments
        .iter()
        .filter(|a| text(a, "kind") == "page")
        .map(|a| {
            json!({"kind": "page", "tab": text(a, "tab"), "host": host.clone().unwrap_or_default(),
                "title": page.as_ref().map(|p| p.title.clone()).unwrap_or_default()})
        })
        .collect();
    session.push(
        person_id,
        json!({"type": "message", "message": {"kind": "person", "id": person_id, "text": typed,
            "suggestion": suggestion, "attachments": shown_attachments}}),
    );
    let site = host.as_deref().map(site_of);
    // Fixed styles need no model: propose one and wait for the person.
    if let (Some(name), Some(site)) = (suggestion.as_deref().and_then(fixed_style), site.clone()) {
        session.push(
            reply_id,
            json!({"type": "message", "message": {"kind": "reply", "id": reply_id, "state": "waiting",
                "phase": null, "blocks": [], "cost": null, "fault": null, "inert": false}}),
        );
        session.push(
            reply_id,
            json!({"type": "block", "block": 0, "value": {"kind": "style", "style": {
                "id": null, "summary": name.0, "site": site, "rules": 1, "state": "proposed"}}}),
        );
        if first {
            let title = name.0.to_owned();
            session.push(reply_id, json!({"type": "titled", "title": title}));
        }
        return json!({"reply": reply_id, "fault": null});
    }
    if suggestion.as_deref() == Some("redesign") {
        session.push(
            reply_id,
            json!({"type": "message", "message": {"kind": "reply", "id": reply_id, "state": "failed",
                "phase": null, "blocks": [], "cost": null, "fault": fault("unsupported"), "inert": false}}),
        );
        return json!({"reply": reply_id, "fault": null});
    }
    session.push(
        reply_id,
        json!({"type": "message", "message": {"kind": "reply", "id": reply_id, "state": "working",
            "phase": if wants_page { json!({"phase": "reading", "site": host.clone().unwrap_or_default()}) } else { json!({"phase": "thinking"}) },
            "blocks": [], "cost": null, "fault": null, "inert": false}}),
    );
    if first {
        let title: String = prompt.chars().take(40).collect();
        session.push(reply_id, json!({"type": "titled", "title": title}));
    }
    let id = session.id.clone();
    let history = session.conversation.clone();
    let new_chat = first;
    drop(st);
    run_turn(id, reply_id, prompt, wants_page, new_chat, history);
    json!({"reply": reply_id, "fault": null})
}

/// Starts the model turn and the thread that turns its updates into events.
fn run_turn(
    id: String,
    reply: u64,
    prompt: String,
    include_page: bool,
    new_chat: bool,
    history: Arc<tokio::sync::Mutex<Conversation>>,
) {
    let Some(shared) = ai_backend::shared_handle() else {
        finish_failed(&id, reply, "The Aries agent did not start.");
        return;
    };
    let (updates, mut incoming) = tokio::sync::mpsc::unbounded_channel::<AiUpdate>();
    let cancel = CancelFlag::new();
    if let Some(session) = state().sessions.iter_mut().find(|s| s.id == id) {
        session.cancel = Some(cancel.clone());
    }
    ai_backend::start_turn(shared, history, prompt, include_page, new_chat, updates, cancel);
    let spawned = std::thread::Builder::new().name("aries-page-assist".into()).spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().build() else {
            finish_failed(&id, reply, "could not start");
            return;
        };
        runtime.block_on(async {
            while let Some(update) = incoming.recv().await {
                on_update(&id, reply, update);
            }
        });
        // The agent dropped its sender: close the reply if it is still open.
        let mut st = state();
        if let Some(session) = st.sessions.iter_mut().find(|s| s.id == id) {
            if session.reply_state(reply).as_deref() == Some("working") {
                session.push(reply, json!({"type": "done", "cost": cost_json()}));
            }
        }
    });
    if spawned.is_err() {
        eprintln!("Aries AI: could not start the page assist thread");
    }
}

fn finish_failed(id: &str, reply: u64, message: &str) {
    let mut st = state();
    if let Some(session) = st.sessions.iter_mut().find(|s| s.id == id) {
        session.push(reply, json!({"type": "failed", "fault": model_fault(message)}));
    }
}

fn on_update(id: &str, reply: u64, update: AiUpdate) {
    let mut st = state();
    let Some(session) = st.sessions.iter_mut().find(|s| s.id == id) else {
        return;
    };
    // Stopped by the person: ignore what still arrives.
    if session.reply_state(reply).as_deref() != Some("working") && session.reply_state(reply).as_deref() != Some("waiting")
    {
        if let AiUpdate::Ask(_, approval) = update {
            approval.answer(false);
        }
        return;
    }
    match update {
        AiUpdate::Delta(more) => {
            session.push_text(reply, &more);
        }
        AiUpdate::Replace(all) => {
            // Rare: the whole text is replaced; start a fresh text block.
            session.push_text(reply, &all);
        }
        AiUpdate::Status(_) => session.push(reply, json!({"type": "phase", "phase": {"phase": "acting"}})),
        AiUpdate::Ask(description, approval) => {
            let block = session
                .messages
                .iter()
                .find(|m| text(m, "kind") == "reply" && m.get("id").and_then(Value::as_u64) == Some(reply))
                .and_then(|m| m.get("blocks").and_then(Value::as_array).map(Vec::len))
                .unwrap_or(0);
            session.push(
                reply,
                json!({"type": "block", "block": block, "value": {"kind": "steps", "steps": [
                    {"index": 0, "label": description, "category": null, "state": "confirm", "reason": null}]}}),
            );
            session.push(reply, json!({"type": "state", "state": "waiting"}));
            session.pending.push(Pending { reply, block, approval });
        }
        AiUpdate::Done => {
            if session.reply_state(reply).as_deref() == Some("working") {
                session.push(reply, json!({"type": "done", "cost": cost_json()}));
            }
        }
        AiUpdate::Failed(message) => {
            session.push(reply, json!({"type": "failed", "fault": model_fault(&message)}));
        }
    }
}

impl Session {
    /// Appends streamed text to the last block when it is text, else to a new one.
    fn push_text(&mut self, reply: u64, delta: &str) {
        let (count, last_is_text, phase_set) = self
            .messages
            .iter()
            .find(|m| text(m, "kind") == "reply" && m.get("id").and_then(Value::as_u64) == Some(reply))
            .map(|m| {
                let blocks = m.get("blocks").and_then(Value::as_array).cloned().unwrap_or_default();
                (
                    blocks.len(),
                    blocks.last().is_some_and(|b| text(b, "kind") == "text"),
                    !m.get("phase").is_none_or(Value::is_null),
                )
            })
            .unwrap_or((0, false, false));
        if phase_set {
            self.push(reply, json!({"type": "phase", "phase": null}));
        }
        let block = if last_is_text { count - 1 } else { count };
        self.push(reply, json!({"type": "text", "block": block, "delta": delta}));
    }
}

fn stop(space: &str) -> bool {
    let mut st = state();
    let Some(id) = st.current.get(space).cloned() else {
        return false;
    };
    let Some(session) = st.sessions.iter_mut().find(|s| s.id == id) else {
        return false;
    };
    if let Some(cancel) = &session.cancel {
        cancel.cancel();
    }
    for pending in session.pending.drain(..) {
        pending.approval.answer(false);
    }
    let open: Vec<u64> = session
        .messages
        .iter()
        .filter(|m| text(m, "kind") == "reply" && matches!(text(m, "state"), "working" | "waiting" | "paused"))
        .filter_map(|m| m.get("id").and_then(Value::as_u64))
        .collect();
    for reply in open {
        session.push(reply, json!({"type": "cancelled"}));
    }
    true
}

fn decide(conversation: &str, reply: u64, block: usize, approve: bool) -> bool {
    let mut st = state();
    let Some(session) = st.sessions.iter_mut().find(|s| s.id == conversation) else {
        return false;
    };
    // A page action waiting for Allow or Deny.
    if let Some(at) = session.pending.iter().position(|p| p.reply == reply && p.block == block) {
        let pending = session.pending.remove(at);
        pending.approval.answer(approve);
        let label = session
            .messages
            .iter()
            .find(|m| text(m, "kind") == "reply" && m.get("id").and_then(Value::as_u64) == Some(reply))
            .and_then(|m| m.pointer(&format!("/blocks/{block}/steps/0/label")).and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        session.push(
            reply,
            json!({"type": "block", "block": block, "value": {"kind": "steps", "steps": [
                {"index": 0, "label": label, "category": null,
                 "state": if approve { "done" } else { "declined" }, "reason": null}]}}),
        );
        session.push(reply, json!({"type": "state", "state": "working"}));
        return true;
    }
    // A style proposal waiting for Apply.
    let style = session
        .messages
        .iter()
        .find(|m| text(m, "kind") == "reply" && m.get("id").and_then(Value::as_u64) == Some(reply))
        .and_then(|m| m.pointer(&format!("/blocks/{block}/style")).cloned());
    let Some(style) = style.filter(|s| text(s, "state") == "proposed") else {
        return false;
    };
    // Find which fixed style was proposed by its summary.
    let summary = text(&style, "summary").to_owned();
    let site = text(&style, "site").to_owned();
    let mut next = style.clone();
    if approve {
        let css = ["darker", "readable"]
            .iter()
            .filter_map(|s| fixed_style(s))
            .find(|(name, _)| *name == summary)
            .map(|(_, css)| css);
        match css.and_then(|css| add_style(&site, &summary, css).map(|id| (id, css))) {
            Some((id, css)) => {
                apply_style(&id, css, true);
                next["id"] = json!(id);
                next["state"] = json!("applied");
            }
            None => next["state"] = json!("full"),
        }
    } else {
        next["state"] = json!("declined");
    }
    session.push(reply, json!({"type": "block", "block": block, "value": {"kind": "style", "style": next}}));
    session.push(reply, json!({"type": "done", "cost": null}));
    true
}
