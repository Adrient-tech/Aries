// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `work_call`: the Work board's data.
//!
//! Shapes follow the upstream UI's `WorkCallV1` / `WorkResponseV1` (`ipc`,
//! MPL-2.0); the rules follow `store` Work documents. Stored here:
//!
//! * environments (a Work canvas: cards, areas, relations, decisions, view);
//! * objectives (the request, its clarifying questions, a user-written plan);
//! * the composer draft per space.
//!
//! Runs are not here. A run needs a model and the agent runtime, so
//! `execute` answers `unavailable`, `work_operation` is refused, and every
//! objective's executions list is empty. Nothing pretends a run happened.

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ids::{new_id, now_ms};
use crate::{Outcome, WorkStore, str_of};

const MAX_ENVIRONMENTS: i64 = 2_000;
const MAX_OBJECTIVES: i64 = 10_000;
const MAX_ELEMENTS: usize = 500;
const MAX_TEXT: usize = 100_000;
const MAX_QUESTIONS: usize = 64;

fn fail(error: &str) -> Value {
    json!({ "kind": "error", "error": error })
}

fn wrap(profile: &str, reply: Value) -> Value {
    json!({ "version": 1, "profile": profile, "reply": reply })
}

fn digest_of(value: &Value) -> String {
    Sha256::digest(value.to_string().as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn rev(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_str).and_then(|r| r.parse().ok())
}

fn short_text(value: Option<&str>, max: usize) -> Option<String> {
    let v = value?.trim();
    (!v.is_empty() && v.len() <= max && !v.chars().any(|c| c == '\0')).then(|| v.to_owned())
}

fn default_view() -> Value {
    json!({ "revision": "1", "x": 0, "y": 0, "zoom_milli": 1000, "placements": [], "areas": [] })
}

impl WorkStore {
    /// Answers a `work_call`.
    pub fn work_call(&self, profile: &str, call: &Value) -> Outcome {
        let mut events = Vec::new();
        let reply = match str_of(call, "kind") {
            Some("environment") => match call.get("request") {
                Some(request) => self.environment(profile, request, &mut events),
                None => fail("invalid"),
            },
            Some("query") => match call.pointer("/request/query") {
                Some(query) => self.query(profile, query),
                None => fail("invalid"),
            },
            Some("author") => match call.get("command") {
                Some(command) => self.author(profile, command, &mut events),
                None => fail("invalid"),
            },
            // Starting, steering and approving runs needs the agent runtime.
            Some("execute") => fail("unavailable"),
            _ => fail("invalid"),
        };
        Outcome { value: wrap(profile, reply), events }
    }

    /// `work_operation`: model-backed operations (plan, run, read public). Refused.
    pub fn work_operation(&self, profile: &str, operation: &str) -> Value {
        json!({ "version": 1, "profile": profile, "operation": operation,
                "state": { "kind": "refused", "error": "unavailable" } })
    }

    /// `work_operation_status`: Aries keeps no operation state.
    pub fn work_operation_status(&self, profile: &str, operation: &str) -> Value {
        json!({ "version": 1, "profile": profile, "operation": operation, "state": { "kind": "unknown" } })
    }

    /// `work_activity`: nothing runs, so there are no live signals.
    pub fn work_activity(&self, profile: &str, work: &str) -> Value {
        json!({ "version": 1, "profile": profile, "work": work, "signals": [], "pages": [], "error": null })
    }

    // ---- environments ----

    fn load_env(&self, id: &str) -> Option<(String, i64, Value)> {
        self.conn
            .lock()
            .query_row("SELECT space,revision,body FROM work_environments WHERE id=?1", [id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
            })
            .optional()
            .ok()
            .flatten()
            .map(|(space, revision, body)| (space, revision, serde_json::from_str(&body).unwrap_or(Value::Null)))
    }

    fn save_env(&self, id: &str, space: &str, revision: i64, body: &Value) -> bool {
        self.conn
            .lock()
            .execute(
                "INSERT INTO work_environments(id,space,revision,touched_ms,body) VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,touched_ms=excluded.touched_ms,body=excluded.body",
                params![id, space, revision, now_ms(), body.to_string()],
            )
            .is_ok()
    }

    fn snapshot(&self, profile: &str, id: &str, space: &str, revision: i64, body: &Value) -> Value {
        json!({
            "version": 1,
            "id": id,
            "profile": profile,
            "space": space,
            "title": body["title"],
            "lifecycle": body["lifecycle"],
            "revision": revision.to_string(),
            "elements": body["elements"],
            "areas": body["areas"],
            "relations": body["relations"],
            "decisions": body["decisions"],
            "view": body["view"],
        })
    }

    fn environment(&self, profile: &str, request: &Value, events: &mut Vec<(String, Value)>) -> Value {
        let inner = match str_of(request, "kind") {
            Some("composer_read") => {
                let Some(space) = str_of(request, "space") else { return fail("invalid") };
                self.composer(profile, space, None)
            }
            Some("composer_save") => {
                let (Some(space), Some(text), Some(expected)) =
                    (str_of(request, "space"), str_of(request, "text"), rev(request, "expected"))
                else {
                    return fail("invalid");
                };
                if text.len() > MAX_TEXT {
                    return fail("invalid");
                }
                self.composer(profile, space, Some((expected, text)))
            }
            Some("list") => {
                let Some(space) = str_of(request, "space") else { return fail("invalid") };
                let limit = request.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 200) as usize;
                self.list_envs(space, str_of(request, "after"), limit)
            }
            Some("open") => {
                let Some(id) = str_of(request, "id") else { return fail("invalid") };
                match self.load_env(id) {
                    Some((space, revision, body)) => {
                        self.set_kv(&format!("selected:{space}"), id);
                        self.touch_env(id);
                        json!({ "kind": "snapshot", "snapshot": self.snapshot(profile, id, &space, revision, &body) })
                    }
                    None => fail("not_found"),
                }
            }
            Some("read") => {
                let Some(id) = str_of(request, "id") else { return fail("invalid") };
                match self.load_env(id) {
                    Some((space, revision, body)) => {
                        json!({ "kind": "snapshot", "snapshot": self.snapshot(profile, id, &space, revision, &body) })
                    }
                    None => fail("not_found"),
                }
            }
            Some("checkpoint") => {
                let (Some(id), Some(expected), Some(view)) = (str_of(request, "id"), rev(request, "expected"), request.get("view"))
                else {
                    return fail("invalid");
                };
                let Some((space, revision, mut body)) = self.load_env(id) else { return fail("not_found") };
                let current = rev(&body["view"], "revision").unwrap_or(1);
                if current != expected {
                    return fail("conflict");
                }
                if view.to_string().len() > 512 * 1024 {
                    return fail("invalid");
                }
                let mut next = view.clone();
                next["revision"] = json!((current + 1).to_string());
                body["view"] = next;
                if !self.save_env(id, &space, revision, &body) {
                    return fail("unavailable");
                }
                json!({ "kind": "checkpointed", "expected": expected.to_string(),
                        "applied_view_revision": (current + 1).to_string(), "replayed": false,
                        "snapshot": self.snapshot(profile, id, &space, revision, &body) })
            }
            Some("command") => {
                let (Some(command), Some(intent)) = (str_of(request, "command"), request.get("intent")) else {
                    return fail("invalid");
                };
                self.env_command(profile, command, intent, request, events)
            }
            _ => fail("invalid"),
        };
        if inner.get("kind").and_then(Value::as_str) == Some("error") {
            return inner;
        }
        json!({ "kind": "environment", "reply": inner })
    }

    fn touch_env(&self, id: &str) {
        let _ = self.conn.lock().execute("UPDATE work_environments SET touched_ms=?2 WHERE id=?1", params![id, now_ms()]);
    }

    fn get_kv(&self, key: &str) -> Option<String> {
        self.conn.lock().query_row("SELECT value FROM work_kv WHERE key=?1", [key], |r| r.get(0)).optional().ok().flatten()
    }

    fn set_kv(&self, key: &str, value: &str) {
        let _ = self.conn.lock().execute(
            "INSERT INTO work_kv(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        );
    }

    /// The composer text for a space; with `save`, replaces it if `expected`
    /// is the current revision.
    fn composer(&self, profile: &str, space: &str, save: Option<(i64, &str)>) -> Value {
        let key = format!("composer:{space}");
        let current: Value = self.get_kv(&key).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({ "revision": 1, "text": "" }));
        let revision = current["revision"].as_i64().unwrap_or(1);
        let mut text = current["text"].as_str().unwrap_or("").to_owned();
        let mut revision_now = revision;
        if let Some((expected, new_text)) = save {
            if expected != revision {
                return fail("conflict");
            }
            revision_now = revision + 1;
            text = new_text.to_owned();
            self.set_kv(&key, &json!({ "revision": revision_now, "text": text }).to_string());
        }
        json!({ "kind": "composer", "draft": { "profile": profile, "space": space,
                "revision": revision_now.to_string(), "text": text } })
    }

    fn list_envs(&self, space: &str, after: Option<&str>, limit: usize) -> Value {
        let conn = self.conn.lock();
        let rows = conn
            .prepare("SELECT id,revision,touched_ms,body FROM work_environments WHERE space=?1 ORDER BY touched_ms DESC,id DESC")
            .and_then(|mut s| {
                s.query_map([space], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)))
                    .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
            });
        let Ok(rows) = rows else { return fail("unavailable") };
        drop(conn);
        let start = match after {
            None => 0,
            Some(id) => rows.iter().position(|r| r.0 == id).map_or(rows.len(), |p| p + 1),
        };
        let page: Vec<_> = rows.iter().skip(start).take(limit).collect();
        let next = (start + page.len() < rows.len()).then(|| page.last().map(|r| r.0.clone())).flatten();
        let works: Vec<Value> = page
            .iter()
            .map(|(id, revision, touched, body)| {
                let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let requests = body["requests"].clone();
                json!({
                    "id": id,
                    "space": space,
                    "title": body["title"],
                    "lifecycle": body["lifecycle"],
                    "revision": revision.to_string(),
                    "name": null,
                    "requests": if requests.is_array() { requests } else { json!([]) },
                    "touched_ms": touched.to_string(),
                    "empty": body["elements"].as_array().is_none_or(Vec::is_empty),
                })
            })
            .collect();
        let selected = self.get_kv(&format!("selected:{space}")).filter(|id| rows.iter().any(|r| &r.0 == id));
        json!({ "kind": "page", "works": works, "next": next, "selected": selected })
    }

    fn env_command(&self, profile: &str, command: &str, intent: &Value, request: &Value, events: &mut Vec<(String, Value)>) -> Value {
        let digest = digest_of(request);
        // A replayed command returns its first result.
        let receipt: Option<(String, String, i64)> = self
            .conn
            .lock()
            .query_row("SELECT digest,work,revision FROM work_receipts WHERE command=?1", [command], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .ok()
            .flatten();
        if let Some((previous, id, applied)) = receipt {
            if previous != digest {
                return fail("conflict");
            }
            return match self.load_env(&id) {
                Some((space, revision, body)) => json!({ "kind": "applied", "command": command,
                    "applied_revision": applied.to_string(), "applied_view_revision": body["view"]["revision"],
                    "replayed": true, "snapshot": self.snapshot(profile, &id, &space, revision, &body) }),
                None => fail("not_found"),
            };
        }
        let (id, space, revision, body) = match str_of(intent, "kind") {
            Some("create") => {
                let (Some(space), Some(title)) = (str_of(intent, "space"), short_text(str_of(intent, "title"), 512).or_else(|| Some(String::new())))
                else {
                    return fail("invalid");
                };
                let count: i64 = self.conn.lock().query_row("SELECT count(*) FROM work_environments", [], |r| r.get(0)).unwrap_or(0);
                if count >= MAX_ENVIRONMENTS {
                    return fail("capacity");
                }
                let id = new_id();
                let body = json!({ "title": title, "lifecycle": "active", "elements": [], "areas": [],
                                   "relations": [], "decisions": [], "requests": [], "view": default_view() });
                (id, space.to_owned(), 1_i64, body)
            }
            Some("edit") => {
                let (Some(id), Some(expected), Some(edit)) = (str_of(intent, "id"), rev(intent, "expected"), intent.get("edit")) else {
                    return fail("invalid");
                };
                let Some((space, revision, mut body)) = self.load_env(id) else { return fail("not_found") };
                if revision != expected {
                    return fail("conflict");
                }
                if let Err(error) = apply_edit(&mut body, edit) {
                    return fail(error);
                }
                (id.to_owned(), space, revision + 1, body)
            }
            _ => return fail("invalid"),
        };
        if !self.save_env(&id, &space, revision, &body) {
            return fail("unavailable");
        }
        let _ = self.conn.lock().execute(
            "INSERT INTO work_receipts(command,digest,work,revision,deleted) VALUES(?1,?2,?3,?4,0)",
            params![command, digest, id, revision],
        );
        self.set_kv(&format!("selected:{space}"), &id);
        events.push(("aries:work-environment-changed".to_owned(), json!({ "profile": profile, "environment": id })));
        json!({ "kind": "applied", "command": command, "applied_revision": revision.to_string(),
                "applied_view_revision": body["view"]["revision"], "replayed": false,
                "snapshot": self.snapshot(profile, &id, &space, revision, &body) })
    }

    // ---- objectives ----

    fn load_objective(&self, id: &str) -> Option<(i64, Value)> {
        self.conn
            .lock()
            .query_row("SELECT revision,body FROM work_objectives WHERE id=?1", [id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .optional()
            .ok()
            .flatten()
            .map(|(revision, body)| (revision, serde_json::from_str(&body).unwrap_or(Value::Null)))
    }

    fn objective_status(body: &Value) -> &'static str {
        if body["plan"].is_object() {
            "plan_ready"
        } else if body["questions"].as_array().is_some_and(|q| q.iter().any(|q| q["state"] == "active")) {
            "needs_input"
        } else {
            "draft"
        }
    }

    fn objective_snapshot(profile: &str, id: &str, revision: i64, body: &Value) -> Value {
        json!({
            "lifecycle": body["lifecycle"],
            "objective_revision": body["objective_revision"].as_i64().unwrap_or(1).to_string(),
            "context_revision": "1",
            "objective_author": "user",
            "schema_version": 1,
            "id": id,
            "profile": profile,
            "revision": revision.to_string(),
            "objective": body["objective"],
            "status": Self::objective_status(body),
            "plan": body["plan"],
            "questions": body["questions"],
        })
    }

    fn query(&self, profile: &str, query: &Value) -> Value {
        match str_of(query, "kind") {
            Some("projection") => {
                let Some(id) = str_of(query, "work") else { return fail("invalid") };
                match self.load_objective(id) {
                    Some((revision, body)) => json!({ "kind": "projection", "projection": {
                        "version": 1, "work": Self::objective_snapshot(profile, id, revision, &body),
                        "executions": [], "interrupted": [], "owners": [] } }),
                    None => fail("not_found"),
                }
            }
            Some("list") => {
                let limit = query.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 200) as usize;
                let after = str_of(query, "after").map(str::to_owned);
                let conn = self.conn.lock();
                let rows = conn
                    .prepare("SELECT id,revision,body FROM work_objectives WHERE (?1 IS NULL OR id<?1) ORDER BY id DESC LIMIT ?2")
                    .and_then(|mut s| {
                        s.query_map(params![after, (limit + 1) as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))
                            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                    });
                let Ok(rows) = rows else { return fail("unavailable") };
                let more = rows.len() > limit;
                let works: Vec<Value> = rows
                    .iter()
                    .take(limit)
                    .map(|(id, revision, body)| {
                        let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                        json!({ "lifecycle": body["lifecycle"], "schema_version": 1, "id": id,
                                "revision": revision.to_string(), "status": Self::objective_status(&body),
                                "objective": body["objective"] })
                    })
                    .collect();
                let next = if more { rows.get(limit - 1).map(|r| r.0.clone()) } else { None };
                json!({ "kind": "page", "works": works, "next": next })
            }
            Some("plan_history") => match str_of(query, "work").and_then(|id| self.load_objective(id)) {
                Some((_, body)) => {
                    let revisions: Vec<Value> = body["plan"]["revision"].as_str().map(|r| vec![json!(r)]).unwrap_or_default();
                    json!({ "kind": "plan_history", "revisions": revisions })
                }
                None => fail("not_found"),
            },
            Some("plan") => match str_of(query, "work").and_then(|id| self.load_objective(id)) {
                Some((_, body)) if body["plan"].is_object() && body["plan"]["revision"].as_str() == str_of(query, "revision") => {
                    json!({ "kind": "plan", "plan": body["plan"] })
                }
                _ => fail("not_found"),
            },
            // Evidence comes from runs; none exist.
            Some("evidence") => fail("not_found"),
            _ => fail("invalid"),
        }
    }

    fn author(&self, profile: &str, command: &Value, events: &mut Vec<(String, Value)>) -> Value {
        let (Some(command_id), Some(intent)) = (str_of(command, "command"), command.get("intent")) else {
            return fail("invalid");
        };
        let digest = digest_of(command);
        let receipt: Option<(String, String, i64, bool)> = self
            .conn
            .lock()
            .query_row("SELECT digest,work,revision,deleted FROM work_receipts WHERE command=?1", [command_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .optional()
            .ok()
            .flatten();
        if let Some((previous, work, revision, deleted)) = receipt {
            if previous != digest {
                return fail("conflict");
            }
            return receipt_reply(command_id, &work, revision, deleted);
        }
        let (id, revision, body, deleted) = match str_of(intent, "kind") {
            Some("create") => {
                let Some(objective) = short_text(str_of(intent, "objective"), MAX_TEXT) else { return fail("invalid") };
                let count: i64 = self.conn.lock().query_row("SELECT count(*) FROM work_objectives", [], |r| r.get(0)).unwrap_or(0);
                if count >= MAX_OBJECTIVES {
                    return fail("capacity");
                }
                let body = json!({ "objective": objective, "objective_revision": 1, "lifecycle": "active",
                                   "questions": [], "plan": null });
                (new_id(), 1_i64, body, false)
            }
            Some("edit") => {
                let (Some(id), Some(expected), Some(edit)) = (str_of(intent, "work"), rev(intent, "expected_revision"), intent.get("edit")) else {
                    return fail("invalid");
                };
                let Some((revision, mut body)) = self.load_objective(id) else { return fail("not_found") };
                if revision != expected {
                    return fail("conflict");
                }
                if let Err(error) = edit_objective(&mut body, edit, revision + 1) {
                    return fail(error);
                }
                (id.to_owned(), revision + 1, body, false)
            }
            Some("delete") => {
                let (Some(id), Some(expected)) = (str_of(intent, "work"), rev(intent, "expected_revision")) else {
                    return fail("invalid");
                };
                let Some((revision, _)) = self.load_objective(id) else { return fail("not_found") };
                if revision != expected {
                    return fail("conflict");
                }
                (id.to_owned(), revision + 1, Value::Null, true)
            }
            _ => return fail("invalid"),
        };
        {
            let conn = self.conn.lock();
            let saved = if deleted {
                conn.execute("DELETE FROM work_objectives WHERE id=?1", [&id])
            } else {
                conn.execute(
                    "INSERT INTO work_objectives(id,revision,touched_ms,body) VALUES(?1,?2,?3,?4)
                     ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,touched_ms=excluded.touched_ms,body=excluded.body",
                    params![id, revision, now_ms(), body.to_string()],
                )
            };
            if saved.is_err() {
                return fail("unavailable");
            }
            let _ = conn.execute(
                "INSERT INTO work_receipts(command,digest,work,revision,deleted) VALUES(?1,?2,?3,?4,?5)",
                params![command_id, digest, id, revision, deleted],
            );
        }
        let _ = profile;
        events.push(("aries:work-changed".to_owned(), json!({ "profile": profile, "work": id })));
        receipt_reply(command_id, &id, revision, deleted)
    }
}

fn receipt_reply(command: &str, work: &str, revision: i64, deleted: bool) -> Value {
    json!({ "kind": "authoring_applied", "receipt": {
        "command": command, "work": work, "applied_revision": revision.to_string(), "deleted": deleted } })
}

fn edit_objective(body: &mut Value, edit: &Value, revision: i64) -> Result<(), &'static str> {
    let questions_len = body["questions"].as_array().map_or(0, Vec::len);
    match str_of(edit, "kind") {
        Some("set_objective") => {
            let objective = short_text(str_of(edit, "objective"), MAX_TEXT).ok_or("invalid")?;
            body["objective"] = json!(objective);
            body["objective_revision"] = json!(revision);
        }
        Some("open_question") => {
            let prompt = short_text(str_of(edit, "prompt"), 2000).ok_or("invalid")?;
            let options: Vec<String> = edit["options"].as_array().map_or_else(Vec::new, |o| o.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect());
            if options.len() > 12 || questions_len >= MAX_QUESTIONS {
                return Err("capacity");
            }
            let question = json!({ "basis_revision": null, "objective_revision": body["objective_revision"].as_i64().map(|r| r.to_string()),
                "state": "active", "author": "user", "answer_author": null, "id": new_id(),
                "prompt": prompt, "options": options, "answer": null });
            body["questions"].as_array_mut().ok_or("invalid")?.push(question);
        }
        Some(which @ ("answer_question" | "dismiss_question")) => {
            let id = str_of(edit, "id").ok_or("invalid")?;
            let question = body["questions"].as_array_mut().and_then(|q| q.iter_mut().find(|q| q["id"] == id)).ok_or("not_found")?;
            if question["state"] != "active" {
                return Err("conflict");
            }
            if which == "answer_question" {
                question["answer"] = json!(short_text(str_of(edit, "answer"), 10_000).ok_or("invalid")?);
                question["state"] = json!("answered");
                question["answer_author"] = json!("user");
            } else {
                question["state"] = json!("dismissed");
            }
        }
        Some("replace_draft") => {
            let nodes = edit.pointer("/proposal/nodes").and_then(Value::as_array).ok_or("invalid")?;
            if nodes.is_empty() || nodes.len() > 64 {
                return Err("invalid");
            }
            // Proposal nodes name their dependencies by `key`; the plan names them by id.
            let ids: Vec<(i64, String)> = nodes.iter().map(|n| (n["key"].as_i64().unwrap_or(-1), new_id())).collect();
            let mut out = Vec::new();
            for (node, (_, id)) in nodes.iter().zip(&ids) {
                let deps: Vec<Value> = node["dependencies"]
                    .as_array()
                    .map_or_else(Vec::new, |d| d.iter().filter_map(|k| ids.iter().find(|(key, _)| Some(*key) == k.as_i64()).map(|(_, id)| json!(id))).collect());
                out.push(json!({ "id": id, "objective": node["objective"], "dependencies": deps, "outputs": node["outputs"] }));
            }
            body["plan"] = json!({ "author": "user", "revision": revision.to_string(),
                "basis_revision": body["objective_revision"].as_i64().unwrap_or(1).to_string(),
                "draft": { "id": new_id(), "nodes": out }, "context": null });
        }
        Some("archive") => body["lifecycle"] = json!("archived"),
        Some("restore") => body["lifecycle"] = json!("active"),
        Some("compact_history") => {}
        _ => return Err("invalid"),
    }
    Ok(())
}

fn apply_edit(body: &mut Value, edit: &Value) -> Result<(), &'static str> {
    let elements_len = body["elements"].as_array().map_or(0, Vec::len);
    let has_element = |body: &Value, id: &str| body["elements"].as_array().is_some_and(|e| e.iter().any(|x| x["id"] == id));
    let has_area = |body: &Value, id: &str| body["areas"].as_array().is_some_and(|e| e.iter().any(|x| x["id"] == id));
    match str_of(edit, "kind") {
        Some("rename") => body["title"] = json!(short_text(str_of(edit, "title"), 512).unwrap_or_default()),
        Some("set_lifecycle") => {
            let l = str_of(edit, "lifecycle").filter(|l| matches!(*l, "active" | "archived")).ok_or("invalid")?;
            body["lifecycle"] = json!(l);
        }
        Some("add") => {
            if elements_len >= MAX_ELEMENTS {
                return Err("capacity");
            }
            let reference = edit.get("reference").filter(|r| r.is_object()).ok_or("invalid")?;
            if !matches!(str_of(reference, "kind"), Some("browser" | "resource" | "objective" | "artifact" | "subject" | "finding" | "source" | "folder" | "link")) {
                return Err("invalid");
            }
            let area = edit.get("area").and_then(Value::as_str);
            if area.is_some_and(|a| !has_area(body, a)) {
                return Err("not_found");
            }
            let id = new_id();
            body["elements"].as_array_mut().ok_or("invalid")?.push(json!({ "id": id, "reference": reference, "area": area }));
        }
        Some("remove") => {
            let id = str_of(edit, "element").ok_or("invalid")?;
            if !has_element(body, id) {
                return Err("not_found");
            }
            body["elements"].as_array_mut().ok_or("invalid")?.retain(|e| e["id"] != id);
            // Relations, decisions and placements that named it go with it.
            body["relations"].as_array_mut().ok_or("invalid")?.retain(|r| r["from"] != id && r["to"] != id);
            body["decisions"].as_array_mut().ok_or("invalid")?.retain(|d| d["element"] != id);
            if let Some(p) = body["view"]["placements"].as_array_mut() {
                p.retain(|x| x["element"] != id);
            }
        }
        Some("create_area") => {
            let title = short_text(str_of(edit, "title"), 256).ok_or("invalid")?;
            if body["areas"].as_array().map_or(0, Vec::len) >= 64 {
                return Err("capacity");
            }
            body["areas"].as_array_mut().ok_or("invalid")?.push(json!({ "id": new_id(), "title": title }));
        }
        Some("rename_area") => {
            let id = str_of(edit, "area").ok_or("invalid")?;
            let title = short_text(str_of(edit, "title"), 256).ok_or("invalid")?;
            let area = body["areas"].as_array_mut().and_then(|a| a.iter_mut().find(|x| x["id"] == id)).ok_or("not_found")?;
            area["title"] = json!(title);
        }
        Some("remove_area") => {
            let id = str_of(edit, "area").ok_or("invalid")?;
            if !has_area(body, id) {
                return Err("not_found");
            }
            body["areas"].as_array_mut().ok_or("invalid")?.retain(|a| a["id"] != id);
            for element in body["elements"].as_array_mut().ok_or("invalid")?.iter_mut() {
                if element["area"] == id {
                    element["area"] = Value::Null;
                }
            }
            if let Some(p) = body["view"]["areas"].as_array_mut() {
                p.retain(|x| x["area"] != id);
            }
        }
        Some("assign_area") => {
            let element = str_of(edit, "element").ok_or("invalid")?;
            let area = edit.get("area").and_then(Value::as_str);
            if area.is_some_and(|a| !has_area(body, a)) {
                return Err("not_found");
            }
            let target = body["elements"].as_array_mut().and_then(|a| a.iter_mut().find(|x| x["id"] == element)).ok_or("not_found")?;
            target["area"] = json!(area);
        }
        Some("relate") => {
            let (from, to) = (str_of(edit, "from").ok_or("invalid")?, str_of(edit, "to").ok_or("invalid")?);
            let kind = str_of(edit, "relation").filter(|k| matches!(*k, "supports" | "uses" | "depends_on" | "same_as" | "contradicts")).ok_or("invalid")?;
            if from == to {
                return Err("invalid");
            }
            if !has_element(body, from) || !has_element(body, to) {
                return Err("not_found");
            }
            if body["relations"].as_array().map_or(0, Vec::len) >= 1000 {
                return Err("capacity");
            }
            let exists = body["relations"].as_array().is_some_and(|r| r.iter().any(|x| x["from"] == from && x["to"] == to && x["kind"] == kind));
            if !exists {
                body["relations"].as_array_mut().ok_or("invalid")?.push(json!({ "id": new_id(), "from": from, "to": to, "kind": kind, "origin": { "kind": "user" } }));
            }
        }
        Some("unrelate") => {
            let id = str_of(edit, "relation").ok_or("invalid")?;
            let relations = body["relations"].as_array_mut().ok_or("invalid")?;
            let before = relations.len();
            relations.retain(|r| r["id"] != id);
            if relations.len() == before {
                return Err("not_found");
            }
        }
        Some("decide") => {
            let element = str_of(edit, "element").ok_or("invalid")?;
            let choice = short_text(str_of(edit, "choice"), 2000).ok_or("invalid")?;
            if !has_element(body, element) {
                return Err("not_found");
            }
            let decisions = body["decisions"].as_array_mut().ok_or("invalid")?;
            decisions.retain(|d| d["element"] != element);
            decisions.push(json!({ "element": element, "choice": choice }));
        }
        Some("undecide") => {
            let element = str_of(edit, "element").ok_or("invalid")?;
            body["decisions"].as_array_mut().ok_or("invalid")?.retain(|d| d["element"] != element);
        }
        Some("name_link") => {
            let element = str_of(edit, "element").ok_or("invalid")?;
            let title = short_text(str_of(edit, "title"), 512).ok_or("invalid")?;
            let target = body["elements"].as_array_mut().and_then(|a| a.iter_mut().find(|x| x["id"] == element)).ok_or("not_found")?;
            if target["reference"]["kind"] != "link" {
                return Err("invalid");
            }
            target["reference"]["title"] = json!(title);
        }
        _ => return Err("invalid"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> WorkStore {
        let p = std::path::Path::new("/nonexistent");
        WorkStore::open_memory(p, p).unwrap()
    }

    #[test]
    fn environment_create_edit_conflict() {
        let s = store();
        let made = s.work_call("p", &json!({ "kind": "environment", "version": 1, "request": {
            "kind": "command", "command": "c1", "intent": { "kind": "create", "space": "sp", "title": "Trip" } } }));
        let snap = made.value["reply"]["reply"]["snapshot"].clone();
        let id = snap["id"].as_str().unwrap().to_owned();
        let edit = |cmd: &str, expected: &str, e: Value| {
            s.work_call("p", &json!({ "kind": "environment", "version": 1, "request": {
                "kind": "command", "command": cmd, "intent": { "kind": "edit", "id": id, "expected": expected, "edit": e } } }))
        };
        let added = edit("c2", "1", json!({ "kind": "add", "reference": { "kind": "link", "url": "https://a.test/", "title": "A" }, "area": null }));
        assert_eq!(added.value["reply"]["reply"]["snapshot"]["elements"].as_array().unwrap().len(), 1);
        assert_eq!(edit("c3", "1", json!({ "kind": "rename", "title": "x" })).value["reply"]["error"], "conflict");
    }

    #[test]
    fn objective_lifecycle() {
        let s = store();
        let made = s.work_call("p", &json!({ "kind": "author", "command": { "version": 1, "command": "a1", "intent": { "kind": "create", "objective": "Plan a trip" } } }));
        let work = made.value["reply"]["receipt"]["work"].as_str().unwrap().to_owned();
        let q = s.work_call("p", &json!({ "kind": "author", "command": { "version": 1, "command": "a2", "intent": {
            "kind": "edit", "work": work, "expected_revision": "1", "edit": { "kind": "open_question", "prompt": "When?", "options": [] } } } }));
        assert_eq!(q.value["reply"]["receipt"]["applied_revision"], "2");
        let proj = s.work_call("p", &json!({ "kind": "query", "request": { "version": 1, "query": { "kind": "projection", "work": work } } }));
        assert_eq!(proj.value["reply"]["projection"]["work"]["status"], "needs_input");
    }
}
