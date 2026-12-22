// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `note_call`: the Markdown notes folder as the Notes page uses it.
//!
//! Shapes follow the upstream UI's `NoteCall` / `NoteResponse` (`ipc`,
//! MPL-2.0); the storage rules live in `aries_ai_notes::page`.

use aries_ai_notes::NoteError;
use aries_ai_notes::page::{PageNote, PageWrite};
use serde_json::{Value, json};

use crate::{Outcome, WorkStore, error_kind, str_of};

const MAX_REQUESTS: usize = 256;

fn summary(note: &PageNote) -> Value {
    json!({
        "id": note.id,
        "revision": note.revision,
        "title": note.title,
        "preview": note.preview,
        "pinned": note.pinned,
        "trashed": note.trashed,
        "editable": note.editable,
        "created_at": note.created_ms.to_string(),
        "modified_at": note.modified_ms.to_string(),
        "path": note.path,
    })
}

fn failure(error: &NoteError) -> Value {
    error_kind(match error {
        NoteError::InvalidName => "invalid",
        NoteError::TooLarge => "too_large",
        NoteError::NotFound => "not_found",
        NoteError::Io(_) => "unavailable",
    })
}

fn applied(note: &PageNote, request: &str) -> Value {
    json!({ "kind": "applied", "request_id": request, "summary": summary(note) })
}

/// What the page is told changed: the note, and the names that may now point
/// somewhere else.
fn changed(profile: &str, notes: &[(&str, Option<&str>)], links: &[&str], reset: bool) -> (String, Value) {
    (
        "aries:notes-changed".to_owned(),
        json!({
            "profile": profile,
            "notes": notes.iter().map(|(id, rev)| json!({ "id": id, "revision": rev })).collect::<Vec<_>>(),
            "reset": reset,
            "links": links,
        }),
    )
}

impl WorkStore {
    /// Answers a `note_call`.
    pub fn note_call(&self, profile: &str, call: &Value) -> Outcome {
        let mut events = Vec::new();
        let response = self.note_response(profile, call, &mut events);
        Outcome { value: json!({ "profile": profile, "response": response }), events }
    }

    fn note_response(&self, profile: &str, call: &Value, events: &mut Vec<(String, Value)>) -> Value {
        let store = &self.notes;
        let id = str_of(call, "id").unwrap_or("");
        match str_of(call, "kind") {
            Some("list") => {
                let Some(query) = call.get("query") else { return error_kind("invalid") };
                let limit = query.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                match store.page_list(
                    str_of(query, "search").unwrap_or(""),
                    query.get("trashed").and_then(Value::as_bool).unwrap_or(false),
                    str_of(query, "after"),
                    limit,
                ) {
                    Ok((items, next)) => {
                        json!({ "kind": "page", "items": items.iter().map(summary).collect::<Vec<_>>(), "next": next })
                    }
                    Err(e) => failure(&e),
                }
            }
            Some("get") => match store.page_get(id) {
                Ok((note, markdown)) => {
                    json!({ "kind": "record", "record": { "summary": summary(&note), "markdown": markdown } })
                }
                Err(e) => failure(&e),
            },
            Some("create") => {
                let (Some(request), Some(markdown)) = (str_of(call, "request_id"), str_of(call, "markdown")) else {
                    return error_kind("invalid");
                };
                let seen = self
                    .note_requests
                    .lock()
                    .iter()
                    .find(|(r, _)| r == request)
                    .map(|(_, note)| note.clone());
                if let Some(existing) = seen {
                    if let Ok((note, _)) = store.page_get(&existing) {
                        return applied(&note, request);
                    }
                }
                match store.page_create(markdown) {
                    Ok(note) => {
                        let mut requests = self.note_requests.lock();
                        requests.push_back((request.to_owned(), note.id.clone()));
                        while requests.len() > MAX_REQUESTS {
                            requests.pop_front();
                        }
                        events.push(changed(profile, &[(note.id.as_str(), Some(note.revision.as_str()))], &[note.title.as_str(), note.id.as_str()], false));
                        applied(&note, request)
                    }
                    Err(e) => failure(&e),
                }
            }
            Some("write") => {
                let (Some(request), Some(base), Some(markdown)) =
                    (str_of(call, "request_id"), str_of(call, "base_revision"), str_of(call, "markdown"))
                else {
                    return error_kind("invalid");
                };
                let settle = call.get("settle").and_then(Value::as_bool).unwrap_or(false);
                let before = store.page_get(id).ok().map(|(n, _)| n);
                match store.page_write(id, base, markdown, settle) {
                    Ok(PageWrite::Applied(note)) => {
                        let mut links: Vec<&str> = Vec::new();
                        if let Some(old) = &before {
                            if old.title != note.title || old.id != note.id {
                                links.extend([old.title.as_str(), old.id.as_str(), note.title.as_str(), note.id.as_str()]);
                            }
                        }
                        if before.as_ref().is_none_or(|old| old.revision != note.revision) {
                            events.push(changed(profile, &[(note.id.as_str(), Some(note.revision.as_str()))], &links, false));
                        }
                        applied(&note, request)
                    }
                    Ok(PageWrite::Conflict(note, markdown)) => json!({
                        "kind": "conflict",
                        "current": { "summary": summary(&note), "markdown": markdown },
                    }),
                    Err(e) => failure(&e),
                }
            }
            Some("set_pinned") => {
                let pinned = call.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                match store.page_set_pinned(id, pinned) {
                    Ok(note) => {
                        events.push(changed(profile, &[(note.id.as_str(), Some(note.revision.as_str()))], &[], false));
                        applied(&note, "")
                    }
                    Err(e) => failure(&e),
                }
            }
            Some("trash") => match store.page_trash(id) {
                Ok(()) => match store.page_get(id) {
                    Ok((note, _)) => {
                        events.push(changed(profile, &[(id, None)], &[note.title.as_str(), id], false));
                        applied(&note, "")
                    }
                    Err(e) => failure(&e),
                },
                Err(e) => failure(&e),
            },
            Some("restore") => match store.page_restore(id) {
                Ok(note) => {
                    events.push(changed(profile, &[(note.id.as_str(), Some(note.revision.as_str()))], &[note.title.as_str(), note.id.as_str()], false));
                    applied(&note, "")
                }
                Err(e) => failure(&e),
            },
            Some("delete") => match store.page_delete(id) {
                Ok(()) => {
                    events.push(changed(profile, &[(id, None)], &[], false));
                    json!({ "kind": "done" })
                }
                Err(e) => failure(&e),
            },
            Some("resolve") => {
                let Some(targets) = call.get("targets").and_then(Value::as_array) else { return error_kind("invalid") };
                let targets: Vec<String> = targets.iter().filter_map(|t| t.as_str().map(str::to_owned)).take(256).collect();
                let items: Vec<Value> = store
                    .page_resolve(&targets)
                    .into_iter()
                    .map(|(target, note)| json!({ "target": target, "note": note.as_ref().map(summary) }))
                    .collect();
                json!({ "kind": "targets", "items": items })
            }
            Some("backlinks") => match store.page_backlinks(id) {
                Ok(items) => json!({ "kind": "page", "items": items.iter().map(summary).collect::<Vec<_>>(), "next": null }),
                Err(e) => failure(&e),
            },
            Some("reveal") => {
                let target = match call.get("id").and_then(Value::as_str) {
                    Some(id) => match store.page_get(id) {
                        Ok((note, _)) => store.dir().join(&note.path),
                        Err(e) => return failure(&e),
                    },
                    None => store.dir().to_path_buf(),
                };
                // Opening the folder is all a file manager can be asked for
                // portably; a single file is shown by opening its folder.
                let folder = if target.is_dir() { target } else { target.parent().map(|p| p.to_path_buf()).unwrap_or_default() };
                match std::process::Command::new("xdg-open").arg(folder).spawn() {
                    Ok(mut child) => {
                        std::thread::spawn(move || {
                            let _ = child.wait();
                        });
                        json!({ "kind": "done" })
                    }
                    Err(_) => error_kind("unavailable"),
                }
            }
            _ => error_kind("invalid"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_write_conflict() {
        let dir = std::env::temp_dir().join(format!("aries-work-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = WorkStore::open_memory(&dir, &dir).unwrap();
        let made = store.note_call("p", &json!({ "kind": "create", "request_id": "a", "markdown": "# Hi\n\nthere" }));
        let summary = made.value["response"]["summary"].clone();
        let again = store.note_call("p", &json!({ "kind": "create", "request_id": "a", "markdown": "# Hi\n\nthere" }));
        assert_eq!(again.value["response"]["summary"]["id"], summary["id"]);
        let stale = store.note_call(
            "p",
            &json!({ "kind": "write", "request_id": "b", "id": summary["id"], "base_revision": "nope", "markdown": "# Hi\n\nchanged" }),
        );
        assert_eq!(stale.value["response"]["kind"], "conflict");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
