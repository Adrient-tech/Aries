//! The `chrome.*` API calls the shim sends to the host.

use std::collections::VecDeque;
use std::time::Instant;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use super::util::tab_value;
use super::{CONTEXT_IDLE, Ctx, ExtHost, REPLY_WAIT, Waiter};
use crate::manifest::Manifest;
use crate::matching;

/// API methods a content context may call; everything else needs a
/// background or extension-page context.
const CONTENT_METHODS: &[&str] = &[
    "ctx.register",
    "runtime.sendMessage",
    "runtime.reply",
    "runtime.openOptionsPage",
    "storage.local.get",
    "storage.local.set",
    "storage.local.remove",
    "storage.local.clear",
    "storage.local.getBytesInUse",
    "storage.sync.get",
    "storage.sync.set",
    "storage.sync.remove",
    "storage.sync.clear",
    "storage.session.get",
    "storage.session.set",
    "storage.session.remove",
    "storage.session.clear",
    "permissions.contains",
    "permissions.getAll",
];

pub(super) struct Call {
    pub ext: String,
    pub kind: String,
    pub ctx: String,
    pub tab: Option<u64>,
    pub url: String,
    pub args: Vec<Value>,
}

impl ExtHost {
    /// Answers one `POST /api` body with `{ok, value}` or `{ok:false, error}`.
    pub(super) fn api(&self, body: &[u8]) -> Value {
        let Ok(request) = serde_json::from_slice::<Value>(body) else {
            return json!({"ok": false, "error": "bad request"});
        };
        let text = |key: &str| request[key].as_str().unwrap_or_default().to_owned();
        let ext = text("ext");
        let kind = text("kind");
        let method = text("method");
        if !self.repo.get(&ext).is_some_and(|r| r.enabled) {
            return json!({"ok": false, "error": "extension is not enabled"});
        }
        if !matches!(kind.as_str(), "bg" | "page" | "content") {
            return json!({"ok": false, "error": "bad context"});
        }
        if kind == "content" && !CONTENT_METHODS.contains(&method.as_str()) {
            return json!({"ok": false, "error": format!("{method} is not available to content scripts")});
        }
        let call = Call {
            ext,
            kind,
            ctx: text("ctx"),
            tab: request["tab"].as_u64(),
            url: text("url"),
            args: request["args"].as_array().cloned().unwrap_or_default(),
        };
        match self.dispatch(&method, &call) {
            Ok(value) => json!({"ok": true, "value": value}),
            Err(error) => json!({"ok": false, "error": error}),
        }
    }

    fn dispatch(&self, method: &str, call: &Call) -> Result<Value, String> {
        let arg = |n: usize| call.args.get(n).cloned().unwrap_or(Value::Null);
        match method {
            "ctx.register" => Ok(self.register(call)),
            "runtime.sendMessage" => self.send_message(call, None, arg(0)),
            "runtime.reply" => {
                self.reply(&arg(0));
                Ok(Value::Null)
            }
            "runtime.openOptionsPage" => {
                let url = self.options_url(&call.ext).ok_or("the extension has no options page")?;
                self.bridge.open_tab(&url, true);
                Ok(Value::Null)
            }
            "tabs.sendMessage" => {
                let tab = arg(0).as_u64().ok_or("tabs.sendMessage needs a tab id")?;
                self.send_message(call, Some(tab), arg(1))
            }
            "tabs.query" => Ok(self.tabs_query(&arg(0))),
            "tabs.get" => {
                let id = arg(0).as_u64().ok_or("bad tab id")?;
                self.bridge
                    .tabs()
                    .iter()
                    .find(|t| t.id == id)
                    .map(tab_value)
                    .ok_or_else(|| format!("No tab with id: {id}."))
            }
            "tabs.getCurrent" => Ok(call
                .tab
                .and_then(|id| self.bridge.tabs().into_iter().find(|t| t.id == id))
                .map_or(Value::Null, |t| tab_value(&t))),
            "tabs.create" => {
                let options = arg(0);
                let url = self.resolve_url(&call.ext, options["url"].as_str().unwrap_or("about:blank"));
                let active = options["active"].as_bool().unwrap_or(true);
                let id = self.bridge.open_tab(&url, active).ok_or("could not open the tab")?;
                Ok(json!({"id": id, "url": url, "active": active}))
            }
            "tabs.update" => {
                let (id, props) = match arg(0) {
                    Value::Number(n) => (n.as_u64(), arg(1)),
                    other => (call.tab, other),
                };
                let id = id.ok_or("tabs.update needs a tab id")?;
                if let Some(url) = props["url"].as_str() {
                    let url = self.resolve_url(&call.ext, url);
                    if !self.bridge.navigate_tab(id, &url) {
                        return Err(format!("No tab with id: {id}."));
                    }
                }
                Ok(self
                    .bridge
                    .tabs()
                    .iter()
                    .find(|t| t.id == id)
                    .map_or(Value::Null, tab_value))
            }
            "tabs.remove" => {
                let ids: Vec<u64> = match arg(0) {
                    Value::Array(list) => list.iter().filter_map(Value::as_u64).collect(),
                    other => other.as_u64().into_iter().collect(),
                };
                for id in ids {
                    self.bridge.close_tab(id);
                }
                Ok(Value::Null)
            }
            "scripting.executeScript" => self.execute_script(call, &arg(0)),
            "tabs.executeScript" => self.execute_script_mv2(call, &arg(0), &arg(1)),
            "scripting.insertCSS" | "scripting.removeCSS" => self.css(call, method, &arg(0)),
            "permissions.contains" => self.permissions_contains(call, &arg(0)),
            "permissions.getAll" => {
                let manifest = self.repo.manifest(&call.ext).ok_or("unknown extension")?;
                Ok(json!({"permissions": manifest.permissions(), "origins": manifest.host_permissions()}))
            }
            m if m.starts_with("action.") => self.action(call, m, &arg(0)),
            m if m.starts_with("declarativeNetRequest.") => self.dnr(call, m, &arg(0)),
            m => match m.strip_prefix("storage.") {
                Some(rest) => self.storage(call, rest),
                None => Err(format!("{m} is not supported in Aries yet")),
            },
        }
    }

    fn action(&self, call: &Call, method: &str, arg: &Value) -> Result<Value, String> {
        let mut state = self.state.lock();
        match method {
            "action.getBadgeText" => Ok(json!(state.actions.get(&call.ext).map(|a| a.badge.clone()).unwrap_or_default())),
            "action.getTitle" => Ok(json!(state.actions.get(&call.ext).and_then(|a| a.title.clone()).unwrap_or_default())),
            "action.getPopup" => Ok(json!(state.actions.get(&call.ext).and_then(|a| a.popup.clone()).unwrap_or_default())),
            "action.setBadgeText" => {
                let text: String = arg["text"].as_str().unwrap_or_default().chars().take(8).collect();
                state.actions.entry(call.ext.clone()).or_default().badge = text;
                Ok(Value::Null)
            }
            "action.setBadgeBackgroundColor" => {
                let color = match &arg["color"] {
                    Value::String(s) => Some(s.clone()),
                    Value::Array(list) if list.len() >= 3 => {
                        let part = |i: usize| list[i].as_u64().unwrap_or(0).min(255);
                        Some(format!("rgb({},{},{})", part(0), part(1), part(2)))
                    }
                    _ => None,
                };
                state.actions.entry(call.ext.clone()).or_default().badge_color = color;
                Ok(Value::Null)
            }
            "action.setTitle" => {
                state.actions.entry(call.ext.clone()).or_default().title = arg["title"].as_str().map(str::to_owned);
                Ok(Value::Null)
            }
            "action.setPopup" => {
                let popup = arg["popup"].as_str().unwrap_or_default().to_owned();
                state.actions.entry(call.ext.clone()).or_default().popup = Some(popup);
                Ok(Value::Null)
            }
            // The icon is taken from the manifest; setIcon is accepted and ignored.
            "action.setIcon" | "action.noop" => Ok(Value::Null),
            other => Err(format!("{other} is not supported in Aries yet")),
        }
    }

    fn dnr(&self, call: &Call, method: &str, arg: &Value) -> Result<Value, String> {
        match method {
            "declarativeNetRequest.updateDynamicRules" => {
                let mut rules: Vec<Value> = self
                    .read_json(&call.ext, "dnr-dynamic.json")
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let remove: Vec<u64> = arg["removeRuleIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_u64)
                    .collect();
                rules.retain(|r| !r["id"].as_u64().is_some_and(|id| remove.contains(&id)));
                for rule in arg["addRules"].as_array().into_iter().flatten() {
                    let id = rule["id"].as_u64();
                    rules.retain(|r| r["id"].as_u64() != id);
                    rules.push(rule.clone());
                }
                self.write_json(&call.ext, "dnr-dynamic.json", &Value::Array(rules))?;
                Ok(Value::Null)
            }
            "declarativeNetRequest.getDynamicRules" => {
                Ok(self.read_json(&call.ext, "dnr-dynamic.json").as_array().map_or(json!([]), |l| json!(l)))
            }
            "declarativeNetRequest.updateEnabledRulesets" => {
                let manifest = self.repo.manifest(&call.ext).ok_or("unknown extension")?;
                let mut enabled = self.enabled_rulesets(&call.ext, &manifest);
                for id in arg["disableRulesetIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    enabled.retain(|e| e != id);
                }
                for id in arg["enableRulesetIds"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if !enabled.iter().any(|e| e == id) {
                        enabled.push(id.to_owned());
                    }
                }
                self.write_json(&call.ext, "dnr-enabled.json", &json!(enabled))?;
                Ok(Value::Null)
            }
            "declarativeNetRequest.getEnabledRulesets" => {
                let manifest = self.repo.manifest(&call.ext).ok_or("unknown extension")?;
                Ok(json!(self.enabled_rulesets(&call.ext, &manifest)))
            }
            other => Err(format!("{other} is not supported in Aries yet")),
        }
    }

    pub(super) fn enabled_rulesets(&self, id: &str, manifest: &Manifest) -> Vec<String> {
        if let Some(list) = self.read_json(id, "dnr-enabled.json").as_array() {
            return list.iter().filter_map(Value::as_str).map(str::to_owned).collect();
        }
        manifest.raw()["declarative_net_request"]["rule_resources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["enabled"].as_bool().unwrap_or(false))
            .filter_map(|r| r["id"].as_str().map(str::to_owned))
            .collect()
    }

    fn permissions_contains(&self, call: &Call, wanted: &Value) -> Result<Value, String> {
        let manifest = self.repo.manifest(&call.ext).ok_or("unknown extension")?;
        let have_perms = manifest.permissions();
        let have_hosts = manifest.host_permissions();
        let list = |key: &str| -> Vec<String> {
            wanted[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        let perms_ok = list("permissions").iter().all(|p| have_perms.contains(p));
        let origins_ok = list("origins")
            .iter()
            .all(|o| have_hosts.iter().any(|h| h == o || h == "<all_urls>"));
        Ok(json!(perms_ok && origins_ok))
    }

    /// Relative addresses name a file of the calling extension.
    fn resolve_url(&self, ext: &str, url: &str) -> String {
        if Url::parse(url).is_ok() {
            url.to_owned()
        } else {
            self.extension_url(ext, url)
        }
    }

    fn tabs_query(&self, filter: &Value) -> Value {
        let active = filter["active"].as_bool();
        let patterns: Vec<String> = match &filter["url"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(list) => list.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            _ => Vec::new(),
        };
        let tabs: Vec<Value> = self
            .bridge
            .tabs()
            .iter()
            .filter(|t| active.is_none_or(|a| a == t.active))
            .filter(|t| {
                patterns.is_empty()
                    || Url::parse(&t.url).is_ok_and(|u| matching::any_matches(&patterns, &u))
            })
            .map(tab_value)
            .collect();
        Value::Array(tabs)
    }

    /// `scripting.executeScript({target:{tabId}, func|files, args})`.
    fn execute_script(&self, call: &Call, details: &Value) -> Result<Value, String> {
        let tab = details["target"]["tabId"].as_u64().ok_or("target.tabId is required")?;
        let code = if let Some(func) = details["func"]["__fn"].as_str() {
            let args = if details["args"].is_array() { details["args"].clone() } else { json!([]) };
            format!("return ({func})(...{args});")
        } else if let Some(files) = details["files"].as_array() {
            self.read_scripts(&call.ext, files.iter().filter_map(Value::as_str))?
        } else {
            return Err("scripting.executeScript needs func or files".to_owned());
        };
        let result = self.eval_body(tab, &code)?;
        Ok(json!([{"frameId": 0, "result": result}]))
    }

    /// MV2 `tabs.executeScript([tabId], {code | file})`.
    fn execute_script_mv2(&self, call: &Call, first: &Value, second: &Value) -> Result<Value, String> {
        let (tab, details) = match first {
            Value::Number(n) => (n.as_u64(), second.clone()),
            other => (None, other.clone()),
        };
        let active = self.bridge.tabs().into_iter().find(|t| t.active).map(|t| t.id);
        let tab = tab.or(active).ok_or("no tab to run the script in")?;
        let code = if let Some(text) = details["code"].as_str() {
            format!("return eval({});", Value::String(text.to_owned()))
        } else if let Some(file) = details["file"].as_str() {
            self.read_scripts(&call.ext, [file])?
        } else {
            return Err("tabs.executeScript needs code or file".to_owned());
        };
        Ok(json!([self.eval_body(tab, &code)?]))
    }

    fn read_scripts<'a>(&self, ext: &str, files: impl IntoIterator<Item = &'a str>) -> Result<String, String> {
        let mut code = String::new();
        for file in files {
            let bytes = self.repo.read_file(ext, file).ok_or("script file not found")?;
            code.push_str(&String::from_utf8_lossy(&bytes));
            code.push_str("\n;\n");
        }
        Ok(code)
    }

    /// Runs `code` as a function body in the tab, so `return` gives the result.
    fn eval_body(&self, tab: u64, code: &str) -> Result<Value, String> {
        self.bridge.eval_in_tab(tab, &format!("(function(){{\n{code}\n}})()"))
    }

    fn css(&self, call: &Call, method: &str, details: &Value) -> Result<Value, String> {
        let tab = details["target"]["tabId"].as_u64().ok_or("target.tabId is required")?;
        let mut css = details["css"].as_str().unwrap_or_default().to_owned();
        for file in details["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let bytes = self.repo.read_file(&call.ext, file).ok_or("css file not found")?;
            css.push_str(&String::from_utf8_lossy(&bytes));
        }
        let digest = format!("{:x}", Sha256::digest(css.as_bytes()));
        let marker = &digest[..16];
        let script = if method == "scripting.insertCSS" {
            format!(
                "(()=>{{const s=document.createElement('style');s.dataset.ariesExt='{marker}';\
                 s.textContent={};(document.head||document.documentElement).appendChild(s);}})()",
                Value::String(css)
            )
        } else {
            format!("document.querySelectorAll('style[data-aries-ext=\"{marker}\"]').forEach(e=>e.remove())")
        };
        self.bridge.eval_in_tab(tab, &script)?;
        Ok(Value::Null)
    }

    fn register(&self, call: &Call) -> Value {
        let mut state = self.state.lock();
        let now = Instant::now();
        state.ctxs.retain(|_, c| now.duration_since(c.seen) < CONTEXT_IDLE);
        state.next_ctx += 1;
        let id = format!("c{}", state.next_ctx);
        state.ctxs.insert(
            id.clone(),
            Ctx {
                ext: call.ext.clone(),
                kind: call.kind.clone(),
                tab: call.tab,
                queue: VecDeque::new(),
                seen: now,
            },
        );
        Value::String(id)
    }

    /// Sends `message` and waits for the first reply. `tab` targets the
    /// content scripts of one tab; otherwise the extension's own pages.
    fn send_message(&self, call: &Call, tab: Option<u64>, message: Value) -> Result<Value, String> {
        let mut state = self.state.lock();
        let sender_tab = state.ctxs.get(&call.ctx).and_then(|c| c.tab).or(call.tab);
        let mut sender = json!({"id": call.ext, "url": call.url});
        if let Some(info) = sender_tab.and_then(|id| self.bridge.tabs().into_iter().find(|t| t.id == id)) {
            sender["tab"] = tab_value(&info);
        }
        state.next_msg += 1;
        let msg_id = state.next_msg;
        let mut recipients = 0usize;
        for (id, ctx) in state.ctxs.iter_mut() {
            if ctx.ext != call.ext || *id == call.ctx {
                continue;
            }
            let wanted = match tab {
                Some(tab) => ctx.kind == "content" && ctx.tab == Some(tab),
                None => ctx.kind != "content",
            };
            if wanted {
                recipients += 1;
                ctx.queue.push_back(json!({
                    "t": "message", "msgId": msg_id, "message": message, "sender": sender,
                }));
            }
        }
        if recipients == 0 {
            return Err("Could not establish connection. Receiving end does not exist.".to_owned());
        }
        state.waiters.insert(msg_id, Waiter { remaining: recipients, value: None });
        self.cv.notify_all();
        let deadline = Instant::now() + REPLY_WAIT;
        loop {
            let done = state
                .waiters
                .get(&msg_id)
                .is_none_or(|w| w.value.is_some() || w.remaining == 0);
            if done {
                let waiter = state.waiters.remove(&msg_id);
                return Ok(waiter.and_then(|w| w.value).unwrap_or(Value::Null));
            }
            let now = Instant::now();
            if now >= deadline {
                state.waiters.remove(&msg_id);
                return Err("The message port closed before a response was received.".to_owned());
            }
            self.cv.wait_for(&mut state, deadline - now);
        }
    }

    fn reply(&self, reply: &Value) {
        let Some(msg_id) = reply["msgId"].as_u64() else { return };
        let mut state = self.state.lock();
        if let Some(waiter) = state.waiters.get_mut(&msg_id) {
            waiter.remaining = waiter.remaining.saturating_sub(1);
            if reply["none"].as_bool() != Some(true) && waiter.value.is_none() {
                waiter.value = Some(reply["value"].clone());
            }
        }
        drop(state);
        self.cv.notify_all();
    }
}
