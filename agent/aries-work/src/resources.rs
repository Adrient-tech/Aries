// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `resource_call`: tasks, task lists, objects and media rows.
//!
//! Ported from the upstream UI `upstream-store/src/hub/resources.rs`,
//! `resources/task_lists.rs`, `resources/task_query.rs` and
//! `upstream-core/src/resources.rs` (MPL-2.0). Rules kept: a write names the
//! revision it edited (a stale one is a `conflict`), a `request_id` makes a
//! write idempotent (replaying it returns the first result, changing its
//! contents under the same id is a `conflict`), trash is soft, a done task
//! stamps its completion time once, and listings are ordered and paged in
//! the database.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ids::{new_id, now_secs};
use crate::{Outcome, WorkStore, error_kind};

const MAX_RESOURCES: i64 = 200_000;
const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_TITLE_BYTES: usize = 2048;
const MAX_STEPS: usize = 200;
const MAX_LISTS: i64 = 256;
const MAX_PAGE: u64 = 200;
const SUMMARY_COLUMNS: &str =
    "id,revision,title,pinned,updated_at,completed,due_date,status,assignee,origin,context_url,context_title,sort_key,work,due_time";

/// The day a task is next answerable for: its planned day or its deadline,
/// whichever comes first.
const DAY_DUE: &str = "CASE WHEN task_deadline IS NULL THEN due_date \
    WHEN due_date IS NULL OR task_deadline<due_date THEN task_deadline ELSE due_date END";

fn err(error: &str) -> Value {
    error_kind(error)
}

fn sql_failed(_: rusqlite::Error) -> Value {
    err("unavailable")
}

fn valid_date(value: &str) -> bool {
    let b = value.as_bytes();
    if !value.is_ascii() || b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |s: &str| s.parse::<u32>().ok();
    match (num(&value[0..4]), num(&value[5..7]), num(&value[8..10])) {
        (Some(y), Some(m), Some(d)) => y >= 1 && (1..=12).contains(&m) && (1..=31).contains(&d),
        _ => false,
    }
}

fn valid_time(value: &str) -> bool {
    let b = value.as_bytes();
    value.is_ascii()
        && b.len() == 5
        && b[2] == b':'
        && value[0..2].parse::<u32>().is_ok_and(|h| h < 24)
        && value[3..5].parse::<u32>().is_ok_and(|m| m < 60)
}

fn opt_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// Fills in the defaults a stored task always carries, so pages see every field.
fn normalize(draft: &mut Value) {
    let Some(content) = draft.get_mut("content") else { return };
    if opt_str(content, "kind") != Some("task") {
        return;
    }
    let Some(map) = content.as_object_mut() else { return };
    let status = map.get("status").and_then(Value::as_str).unwrap_or("open").to_owned();
    map.insert("status".into(), json!(status));
    map.insert("completed".into(), json!(status == "done"));
    for key in ["assignee", "origin"] {
        map.entry(key).or_insert(json!("user"));
    }
    map.entry("description").or_insert(json!(""));
    map.entry("due_date").or_insert(Value::Null);
    let details = map.entry("details").or_insert_with(|| json!({}));
    if let Some(details) = details.as_object_mut() {
        details.entry("list").or_insert(Value::Null);
        details.entry("inbox").or_insert(json!(false));
        details.entry("priority").or_insert(json!("none"));
        details.entry("steps").or_insert(json!([]));
        details.entry("completed_at").or_insert(Value::Null);
        details.entry("deadline").or_insert(Value::Null);
        details.entry("duration").or_insert(Value::Null);
    }
}

/// Whether a draft is storable. Notes are Markdown files and media rows are
/// minted only by an import, so neither is accepted here.
fn validate_draft(draft: &Value) -> bool {
    let Some(title) = opt_str(draft, "title") else { return false };
    if title.len() > MAX_TITLE_BYTES || title.chars().any(|c| c == '\0') {
        return false;
    }
    if !draft.get("pinned").is_some_and(Value::is_boolean) {
        return false;
    }
    if !draft.get("related").is_some_and(|r| r.as_array().is_some_and(|a| a.len() <= 64 && a.iter().all(Value::is_string))) {
        return false;
    }
    let Some(content) = draft.get("content") else { return false };
    match opt_str(content, "kind") {
        Some("task") => validate_task(title, content),
        Some("object") => content.get("object").is_some_and(Value::is_object) && !title.trim().is_empty(),
        _ => false,
    }
}

fn validate_task(title: &str, content: &Value) -> bool {
    if title.trim().is_empty() {
        return false;
    }
    if opt_str(content, "description").is_none_or(|d| d.len() > 100_000) {
        return false;
    }
    let status = opt_str(content, "status").unwrap_or("open");
    if !matches!(status, "open" | "active" | "blocked" | "done") {
        return false;
    }
    if content.get("completed").and_then(Value::as_bool) != Some(status == "done") {
        return false;
    }
    for key in ["assignee", "origin"] {
        if !matches!(opt_str(content, key), Some("user" | "agent")) {
            return false;
        }
    }
    let date = opt_str(content, "due_date");
    if date.is_some_and(|d| !valid_date(d)) {
        return false;
    }
    match opt_str(content, "due_time") {
        Some(t) if date.is_none() || !valid_time(t) => return false,
        _ => {}
    }
    if let Some(context) = content.get("context").filter(|c| !c.is_null()) {
        let url = opt_str(context, "url").unwrap_or("");
        let ok_url = (url.starts_with("http://") || url.starts_with("https://"))
            && url.len() <= 4096
            && !url.chars().any(char::is_control);
        if !ok_url || opt_str(context, "title").is_none_or(|t| t.len() > MAX_TITLE_BYTES) {
            return false;
        }
    }
    let Some(details) = content.get("details") else { return false };
    if !matches!(opt_str(details, "priority"), Some("none" | "low" | "medium" | "high")) {
        return false;
    }
    if details.get("deadline").and_then(Value::as_str).is_some_and(|d| !valid_date(d)) {
        return false;
    }
    if details.get("duration").and_then(Value::as_u64).is_some_and(|m| m > 7 * 24 * 60) {
        return false;
    }
    let steps = details.get("steps").and_then(Value::as_array);
    steps.is_some_and(|steps| {
        steps.len() <= MAX_STEPS
            && steps.iter().all(|s| {
                opt_str(s, "id").is_some_and(|i| !i.is_empty() && i.len() <= 64)
                    && opt_str(s, "title").is_some_and(|t| t.len() <= MAX_TITLE_BYTES)
                    && s.get("completed").is_some_and(Value::is_boolean)
            })
    })
}

/// Text a search matches: title, description, steps, or an object's strings.
fn search_text(draft: &Value) -> String {
    let mut text = opt_str(draft, "title").unwrap_or("").to_owned();
    let content = draft.get("content").unwrap_or(&Value::Null);
    match opt_str(content, "kind") {
        Some("task") => {
            text.push('\n');
            text.push_str(opt_str(content, "description").unwrap_or(""));
            if let Some(steps) = content.pointer("/details/steps").and_then(Value::as_array) {
                for step in steps {
                    text.push('\n');
                    text.push_str(opt_str(step, "title").unwrap_or(""));
                }
            }
        }
        Some("object") => collect_strings(content.get("object").unwrap_or(&Value::Null), &mut text, 0),
        Some("media") => {
            text.push('\n');
            text.push_str(content.pointer("/asset/name").and_then(Value::as_str).unwrap_or(""));
        }
        _ => {}
    }
    text.to_lowercase()
}

fn collect_strings(value: &Value, out: &mut String, depth: usize) {
    if depth > 12 || out.len() > 64 * 1024 {
        return;
    }
    match value {
        Value::String(s) => {
            out.push('\n');
            out.push_str(s);
        }
        Value::Array(items) => items.iter().for_each(|v| collect_strings(v, out, depth + 1)),
        Value::Object(map) => map.values().for_each(|v| collect_strings(v, out, depth + 1)),
        _ => {}
    }
}

fn digest_of(value: &Value) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn read_summary(row: &Row) -> rusqlite::Result<Value> {
    let context = match (row.get::<_, Option<String>>(10)?, row.get::<_, Option<String>>(11)?) {
        (Some(url), Some(title)) => json!({ "url": url, "title": title }),
        _ => Value::Null,
    };
    Ok(json!({
        "id": row.get::<_, String>(0)?,
        "revision": row.get::<_, i64>(1)?.to_string(),
        "title": row.get::<_, String>(2)?,
        "pinned": row.get::<_, bool>(3)?,
        "updated_at": row.get::<_, i64>(4)?.to_string(),
        "completed": row.get::<_, Option<bool>>(5)?,
        "due_date": row.get::<_, Option<String>>(6)?,
        "due_time": row.get::<_, Option<String>>(14)?,
        "status": row.get::<_, Option<String>>(7)?,
        "assignee": row.get::<_, Option<String>>(8)?,
        "origin": row.get::<_, Option<String>>(9)?,
        "context": context,
        "sort_key": row.get::<_, Option<String>>(12)?,
        "work": row.get::<_, Option<String>>(13)?,
    }))
}

/// A stored resource as `ResourceRecord`.
pub(crate) fn get_record(conn: &Connection, id: &str) -> rusqlite::Result<Option<Value>> {
    conn.query_row(
        "SELECT id,revision,created_at,updated_at,trashed,body FROM user_resources WHERE id=?1",
        [id],
        |row| {
            let body: String = row.get(5)?;
            let draft: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "revision": row.get::<_, i64>(1)?.to_string(),
                "created_at": row.get::<_, i64>(2)?.to_string(),
                "updated_at": row.get::<_, i64>(3)?.to_string(),
                "trashed": row.get::<_, bool>(4)?,
                "draft": draft,
            }))
        },
    )
    .optional()
}

fn task_lists(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut statement =
        conn.prepare("SELECT id FROM task_lists WHERE deleted=0 ORDER BY title COLLATE NOCASE,id")?;
    let ids = statement.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    ids.iter().map(|id| read_list(conn, id)).collect()
}

fn read_list(conn: &Connection, id: &str) -> rusqlite::Result<Value> {
    conn.query_row(
        "SELECT id,title,revision,deleted,(SELECT count(*) FROM user_resources WHERE task_list=task_lists.id AND trashed=0 AND completed=0) FROM task_lists WHERE id=?1",
        [id],
        |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?,
                "title": row.get::<_, String>(1)?,
                "revision": row.get::<_, i64>(2)?.to_string(),
                "deleted": row.get::<_, bool>(3)?,
                "count": row.get::<_, i64>(4)?,
            }))
        },
    )
}

fn counts(conn: &Connection, today: &str) -> rusqlite::Result<Value> {
    conn.query_row(
        &format!(
            "SELECT count(*) FILTER (WHERE trashed=0 AND completed=0 AND day_due<=?1),
            count(*) FILTER (WHERE trashed=0 AND completed=0 AND day_due<?1),
            count(*) FILTER (WHERE trashed=0 AND completed=0 AND day_due>?1),
            count(*) FILTER (WHERE trashed=0 AND completed=0),
            count(*) FILTER (WHERE trashed=0 AND completed=1),
            count(*) FILTER (WHERE trashed=1),
            count(*) FILTER (WHERE trashed=0 AND completed=0 AND task_inbox=1)
            FROM (SELECT trashed,completed,task_inbox,{DAY_DUE} AS day_due
                FROM user_resources WHERE kind='task')"
        ),
        [today],
        |row| {
            Ok(json!({
                "inbox": row.get::<_, i64>(6)?,
                "today": row.get::<_, i64>(0)?,
                "overdue": row.get::<_, i64>(1)?,
                "upcoming": row.get::<_, i64>(2)?,
                "all": row.get::<_, i64>(3)?,
                "completed": row.get::<_, i64>(4)?,
                "trash": row.get::<_, i64>(5)?,
            }))
        },
    )
}

type Position = (i64, i64, i64, i64, String, String, String, String);

fn list_tasks(conn: &Connection, query: &Value) -> Result<Value, Value> {
    let view = opt_str(query, "view").unwrap_or("");
    let predicate = match view {
        "inbox" => "trashed=0 AND completed=0 AND task_inbox=1",
        "today" => "trashed=0 AND completed=0 AND day_due<=?1",
        "upcoming" => "trashed=0 AND completed=0 AND day_due>?1",
        "all" => "trashed=0",
        "completed" => "trashed=0 AND completed=1",
        "trash" => "trashed=1",
        _ => return Err(err("invalid")),
    };
    let today = opt_str(query, "today").filter(|d| valid_date(d)).ok_or_else(|| err("invalid"))?;
    let list = query.get("list").and_then(Value::as_str).map(str::to_owned);
    let search = opt_str(query, "search").unwrap_or("").trim().to_lowercase();
    let limit = query.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, MAX_PAGE) as usize;
    // The cursor holds the last row's ordering values and is bound to the whole query.
    let boundary: Position = match opt_str(query, "after") {
        None => (-1, 0, 0, 0, String::new(), String::new(), String::new(), String::new()),
        Some(text) => {
            let cursor: Value = serde_json::from_str(text).map_err(|_| err("invalid"))?;
            let same = opt_str(&cursor, "view") == Some(view)
                && cursor.get("list").and_then(Value::as_str).map(str::to_owned) == list
                && opt_str(&cursor, "today") == Some(today)
                && opt_str(&cursor, "search") == Some(search.as_str());
            if !same {
                return Err(err("invalid"));
            }
            let p = cursor.get("position").and_then(Value::as_array).ok_or_else(|| err("invalid"))?;
            let int = |i: usize| p.get(i).and_then(Value::as_i64).ok_or_else(|| err("invalid"));
            let text = |i: usize| p.get(i).and_then(Value::as_str).map(str::to_owned).ok_or_else(|| err("invalid"));
            (int(0)?, int(1)?, int(2)?, int(3)?, text(4)?, text(5)?, text(6)?, text(7)?)
        }
    };
    let all_counts = counts(conn, today).map_err(sql_failed)?;
    let sql = format!(
        "WITH dated AS (
        SELECT *, {DAY_DUE} AS day_due FROM user_resources WHERE kind='task'
    ), ordered AS (
        SELECT {SUMMARY_COLUMNS},
        CASE WHEN completed=1 THEN 5 WHEN day_due IS NULL THEN 4
            WHEN day_due<?1 THEN 0 WHEN day_due=?1 THEN 1
            WHEN day_due=date(?1,'+1 day') THEN 2 ELSE 3 END AS section,
        CASE status WHEN 'blocked' THEN 0 WHEN 'active' THEN 1 WHEN 'open' THEN 2 ELSE 3 END AS rank,
        CASE WHEN completed=1 THEN 0 ELSE 1-pinned END AS unpinned, CASE WHEN completed=1 THEN 0 ELSE sort_key IS NULL END AS unplaced,
        CASE WHEN completed=1 THEN '' ELSE coalesce(sort_key,'') END AS position, CASE WHEN completed=1 THEN printf('%020d',9223372036854775807-coalesce(CAST(task_completed_at AS INTEGER),0)) ELSE coalesce(day_due,'9999-12-31') END AS day,
        coalesce(due_time,'24:00') AS clock, task_list,task_inbox,task_priority,task_steps,task_steps_done,task_completed_at,task_deadline,task_duration
        FROM dated WHERE ({predicate}) AND instr(search_text,?2)>0 AND (?12 IS NULL OR task_list=?12)
    ) SELECT {SUMMARY_COLUMNS},section,rank,unpinned,unplaced,position,day,clock,task_list,task_inbox,task_priority,task_steps,task_steps_done,task_completed_at,task_deadline,task_duration FROM ordered
    WHERE (section,rank,unpinned,unplaced,position,day,clock,id)>(?3,?4,?5,?6,?7,?8,?9,?10)
    ORDER BY section,rank,unpinned,unplaced,position,day,clock,id LIMIT ?11"
    );
    let mut statement = conn.prepare(&sql).map_err(sql_failed)?;
    let rows = statement
        .query_map(
            params![
                today, search, boundary.0, boundary.1, boundary.2, boundary.3, boundary.4, boundary.5,
                boundary.6, boundary.7, (limit + 1) as i64, list
            ],
            |row| {
                let summary = read_summary(row)?;
                let id = summary["id"].as_str().unwrap_or("").to_owned();
                let position = json!([
                    row.get::<_, i64>(15)?,
                    row.get::<_, i64>(16)?,
                    row.get::<_, i64>(17)?,
                    row.get::<_, i64>(18)?,
                    row.get::<_, String>(19)?,
                    row.get::<_, String>(20)?,
                    row.get::<_, String>(21)?,
                    id.clone()
                ]);
                let meta = json!({
                    "id": id,
                    "list": row.get::<_, Option<String>>(22)?,
                    "inbox": row.get::<_, bool>(23)?,
                    "priority": row.get::<_, String>(24)?,
                    "steps": row.get::<_, i64>(25)?,
                    "steps_done": row.get::<_, i64>(26)?,
                    "completed_at": row.get::<_, Option<String>>(27)?,
                    "deadline": row.get::<_, Option<String>>(28)?,
                    "duration": row.get::<_, Option<i64>>(29)?,
                });
                Ok((summary, position, meta))
            },
        )
        .map_err(sql_failed)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_failed)?;
    let more = rows.len() > limit;
    let rows: Vec<_> = rows.into_iter().take(limit).collect();
    let next = if more {
        rows.last().map(|(_, position, _)| {
            json!({ "view": view, "list": list, "today": today, "search": search, "position": position }).to_string()
        })
    } else {
        None
    };
    Ok(json!({
        "kind": "task_page",
        "lists": task_lists(conn).map_err(sql_failed)?,
        "metadata": rows.iter().map(|r| r.2.clone()).collect::<Vec<_>>(),
        "items": rows.iter().map(|r| r.0.clone()).collect::<Vec<_>>(),
        "next": next,
        "counts": all_counts,
    }))
}

fn list_resources(conn: &Connection, query: &Value) -> Result<Value, Value> {
    let kind = match opt_str(query, "kind") {
        Some(k @ ("task" | "object" | "media" | "note")) => k,
        _ => return Err(err("invalid")),
    };
    let search = opt_str(query, "search").unwrap_or("").trim().to_lowercase();
    let trashed = query.get("trashed").and_then(Value::as_bool).unwrap_or(false);
    let completed = query.get("completed").and_then(Value::as_bool);
    let limit = query.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, MAX_PAGE) as usize;
    let (pinned, id) = match opt_str(query, "after") {
        None => (2_i64, "\u{10FFFF}".to_owned()),
        Some(text) => {
            let (p, i) = text.split_once('|').ok_or_else(|| err("invalid"))?;
            (p.parse::<i64>().map_err(|_| err("invalid"))?, i.to_owned())
        }
    };
    let mut statement = conn
        .prepare(&format!("SELECT {SUMMARY_COLUMNS} FROM user_resources WHERE kind=?1 AND trashed=?2 AND (?7 IS NULL OR completed=?7) AND instr(search_text,?3)>0 AND (pinned<?4 OR (pinned=?4 AND id<?5)) ORDER BY pinned DESC,id DESC LIMIT ?6"))
        .map_err(sql_failed)?;
    let mut rows = statement
        .query_map(params![kind, trashed, search, pinned, id, (limit + 1) as i64, completed], |row| {
            Ok((read_summary(row)?, row.get::<_, bool>(3)?))
        })
        .map_err(sql_failed)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sql_failed)?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = if more {
        rows.last().map(|(s, p)| format!("{}|{}", i64::from(*p), s["id"].as_str().unwrap_or("")))
    } else {
        None
    };
    Ok(json!({ "kind": "page", "items": rows.into_iter().map(|r| r.0).collect::<Vec<_>>(), "next": next }))
}

/// Applies one `TaskField` to a task draft.
fn apply_field(draft: &mut Value, field: &Value) -> bool {
    let Some(which) = opt_str(field, "field") else { return false };
    if which == "title" {
        let Some(v) = opt_str(field, "value") else { return false };
        draft["title"] = json!(v);
        return true;
    }
    if which == "pinned" {
        let Some(v) = field.get("value").and_then(Value::as_bool) else { return false };
        draft["pinned"] = json!(v);
        return true;
    }
    let Some(content) = draft.get_mut("content") else { return false };
    match which {
        "description" => content["description"] = field.get("value").cloned().unwrap_or(Value::Null),
        "status" => {
            let Some(v) = opt_str(field, "value") else { return false };
            content["status"] = json!(v);
            content["completed"] = json!(v == "done");
        }
        "schedule" => {
            content["due_date"] = field.get("date").cloned().unwrap_or(Value::Null);
            match field.get("time").filter(|t| !t.is_null()) {
                Some(t) => content["due_time"] = t.clone(),
                None => {
                    if let Some(map) = content.as_object_mut() {
                        map.remove("due_time");
                    }
                }
            }
        }
        "deadline" => content["details"]["deadline"] = field.get("date").cloned().unwrap_or(Value::Null),
        "duration" => content["details"]["duration"] = field.get("minutes").cloned().unwrap_or(Value::Null),
        "organization" => {
            content["details"]["list"] = field.get("list").cloned().unwrap_or(Value::Null);
            content["details"]["inbox"] = field.get("inbox").cloned().unwrap_or(json!(false));
        }
        "priority" => content["details"]["priority"] = field.get("value").cloned().unwrap_or(Value::Null),
        "steps" => content["details"]["steps"] = field.get("value").cloned().unwrap_or(Value::Null),
        "position" => match field.get("sort_key").filter(|k| !k.is_null()) {
            Some(k) => content["sort_key"] = k.clone(),
            None => {
                if let Some(map) = content.as_object_mut() {
                    map.remove("sort_key");
                }
            }
        },
        _ => return false,
    }
    true
}

/// Whether the draft currently holds a field's value (an `expect` check).
fn holds(draft: &Value, field: &Value) -> bool {
    let content = draft.get("content").unwrap_or(&Value::Null);
    let details = content.get("details").unwrap_or(&Value::Null);
    let same = |a: Option<&Value>, b: Option<&Value>| a.unwrap_or(&Value::Null) == b.unwrap_or(&Value::Null);
    match opt_str(field, "field") {
        Some("title") => same(draft.get("title"), field.get("value")),
        Some("description") => same(content.get("description"), field.get("value")),
        Some("status") => same(content.get("status"), field.get("value")),
        Some("schedule") => same(content.get("due_date"), field.get("date")) && same(content.get("due_time"), field.get("time")),
        Some("deadline") => same(details.get("deadline"), field.get("date")),
        Some("duration") => same(details.get("duration"), field.get("minutes")),
        Some("organization") => same(details.get("list"), field.get("list")) && same(details.get("inbox"), field.get("inbox")),
        Some("priority") => same(details.get("priority"), field.get("value")),
        Some("steps") => same(details.get("steps"), field.get("value")),
        Some("pinned") => same(draft.get("pinned"), field.get("value")),
        Some("position") => same(content.get("sort_key"), field.get("sort_key")),
        _ => false,
    }
}

fn change(profile: &str, kind: &str, id: &str, revision: i64) -> (String, Value) {
    (
        "aries:resource-changed".to_owned(),
        json!({ "profile": profile, "kind": kind, "id": id, "revision": revision.to_string() }),
    )
}

/// Inserts or replaces a resource row from its draft. Used by `mutate` and by
/// the media import.
pub(crate) fn write_row(
    tx: &rusqlite::Transaction,
    id: &str,
    revision: i64,
    created: i64,
    trashed: bool,
    draft: &Value,
) -> rusqlite::Result<()> {
    let body = draft.to_string();
    let content = draft.get("content").unwrap_or(&Value::Null);
    let kind = opt_str(content, "kind").unwrap_or("task");
    let is_task = kind == "task";
    let details = content.get("details").unwrap_or(&Value::Null);
    let steps = details.get("steps").and_then(Value::as_array);
    let context = content.get("context").filter(|c| !c.is_null());
    tx.execute(
        "INSERT INTO user_resources(id,kind,revision,title,pinned,trashed,created_at,updated_at,body,search_text,completed,due_date,status,assignee,origin,context_url,context_title,sort_key,work,due_time,task_list,task_inbox,task_priority,task_steps,task_steps_done,task_completed_at,task_deadline,task_duration)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28)
         ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,title=excluded.title,pinned=excluded.pinned,trashed=excluded.trashed,updated_at=excluded.updated_at,body=excluded.body,search_text=excluded.search_text,completed=excluded.completed,due_date=excluded.due_date,status=excluded.status,assignee=excluded.assignee,origin=excluded.origin,context_url=excluded.context_url,context_title=excluded.context_title,sort_key=excluded.sort_key,work=excluded.work,due_time=excluded.due_time,task_list=excluded.task_list,task_inbox=excluded.task_inbox,task_priority=excluded.task_priority,task_steps=excluded.task_steps,task_steps_done=excluded.task_steps_done,task_completed_at=excluded.task_completed_at,task_deadline=excluded.task_deadline,task_duration=excluded.task_duration",
        params![
            id,
            kind,
            revision,
            opt_str(draft, "title").unwrap_or(""),
            draft.get("pinned").and_then(Value::as_bool).unwrap_or(false),
            trashed,
            created,
            now_secs(),
            body,
            search_text(draft),
            is_task.then(|| content.get("completed").and_then(Value::as_bool).unwrap_or(false)),
            if is_task { opt_str(content, "due_date") } else { None },
            if is_task { opt_str(content, "due_time") } else { None },
            if is_task { opt_str(content, "status") } else { None },
            if is_task { opt_str(content, "assignee") } else { None },
            if is_task { opt_str(content, "origin") } else { None },
            context.and_then(|c| opt_str(c, "url")),
            context.and_then(|c| opt_str(c, "title")),
            if is_task { opt_str(content, "sort_key") } else { None },
            if is_task { opt_str(content, "work") } else { None },
            if is_task { details.get("list").and_then(Value::as_str) } else { None },
            is_task && details.get("inbox").and_then(Value::as_bool).unwrap_or(false),
            opt_str(details, "priority").unwrap_or("none"),
            steps.map_or(0, |s| s.len() as i64),
            steps.map_or(0, |s| s.iter().filter(|x| x.get("completed").and_then(Value::as_bool) == Some(true)).count() as i64),
            opt_str(details, "completed_at"),
            opt_str(details, "deadline"),
            details.get("duration").and_then(Value::as_i64),
        ],
    )?;
    Ok(())
}

impl WorkStore {
    /// Answers a `resource_call`. `profile` is the page's `expectedProfile`.
    pub fn resource_call(&self, profile: &str, call: &Value) -> Outcome {
        let mut events = Vec::new();
        let response = self.resource_response(profile, call, &mut events);
        Outcome {
            value: json!({ "profile": profile, "response": response }),
            events,
        }
    }

    fn resource_response(&self, profile: &str, call: &Value, events: &mut Vec<(String, Value)>) -> Value {
        let mut conn = self.conn.lock();
        match opt_str(call, "kind") {
            Some("acknowledge") => {
                let Some(request) = opt_str(call, "request_id") else { return err("invalid") };
                let done = conn
                    .execute("DELETE FROM task_list_receipts WHERE request_id=?1 AND retained=0", [request])
                    .and_then(|_| conn.execute("DELETE FROM user_resource_receipts WHERE request_id=?1 AND retained=0", [request]));
                match done {
                    Ok(_) => json!({ "kind": "acknowledged" }),
                    Err(_) => err("unavailable"),
                }
            }
            Some("get") => {
                let Some(id) = opt_str(call, "id") else { return err("invalid") };
                match get_record(&conn, id) {
                    Ok(Some(record)) => json!({ "kind": "record", "record": record }),
                    Ok(None) => err("not_found"),
                    Err(_) => err("unavailable"),
                }
            }
            Some("list") => call
                .get("query")
                .map_or_else(|| Err(err("invalid")), |q| list_resources(&conn, q))
                .unwrap_or_else(|e| e),
            Some("list_tasks") => call
                .get("query")
                .map_or_else(|| Err(err("invalid")), |q| list_tasks(&conn, q))
                .unwrap_or_else(|e| e),
            Some("task_overview") => {
                let Some(today) = opt_str(call, "today").filter(|d| valid_date(d)) else { return err("invalid") };
                match (task_lists(&conn), counts(&conn, today)) {
                    (Ok(lists), Ok(counts)) => json!({ "kind": "task_overview", "lists": lists, "counts": counts }),
                    _ => err("unavailable"),
                }
            }
            Some("mutate") => {
                let Some(command) = call.get("command") else { return err("invalid") };
                match mutate(&mut conn, profile, command, events) {
                    Ok(value) | Err(value) => value,
                }
            }
            _ => err("invalid"),
        }
    }
}

fn mutate(conn: &mut Connection, profile: &str, command: &Value, events: &mut Vec<(String, Value)>) -> Result<Value, Value> {
    let request_id = opt_str(command, "request_id").filter(|r| !r.is_empty() && r.len() <= 128).ok_or_else(|| err("invalid"))?;
    let intent = command.get("intent").ok_or_else(|| err("invalid"))?;
    let kind = opt_str(intent, "kind").ok_or_else(|| err("invalid"))?;
    if matches!(kind, "create_task_list" | "rename_task_list" | "delete_task_list") {
        return mutate_list(conn, profile, request_id, command, intent, events);
    }
    let encoded = command.to_string();
    if encoded.len() > MAX_BODY_BYTES {
        return Err(err("invalid"));
    }
    let digest = digest_of(command);
    let tx = conn.transaction().map_err(sql_failed)?;
    let receipt: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT digest,resource_id,revision FROM user_resource_receipts WHERE request_id=?1",
            [request_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(sql_failed)?;
    if let Some((previous, id, applied)) = receipt {
        if previous != digest {
            return Err(err("conflict"));
        }
        let record = get_record(&tx, &id).map_err(sql_failed)?.ok_or_else(|| err("outcome_unknown"))?;
        return Ok(json!({ "kind": "applied", "request_id": request_id, "applied_revision": applied.to_string(), "record": record }));
    }
    let receipts: i64 = tx.query_row("SELECT count(*) FROM user_resource_receipts", [], |r| r.get(0)).map_err(sql_failed)?;
    if receipts >= 100_000 {
        return Err(err("capacity"));
    }
    let now = now_secs();
    let retained_receipt = kind == "create";
    let (id, mut draft, revision, created, trashed) = match kind {
        "create" => {
            let count: i64 = tx.query_row("SELECT count(*) FROM user_resources", [], |r| r.get(0)).map_err(sql_failed)?;
            if count >= MAX_RESOURCES {
                return Err(err("capacity"));
            }
            let mut draft = intent.get("draft").cloned().ok_or_else(|| err("invalid"))?;
            normalize(&mut draft);
            if !validate_draft(&draft) {
                return Err(err("invalid"));
            }
            (new_id(), draft, 1_i64, now, false)
        }
        // Preserving an artifact copies a Work run's output, and Aries has no
        // runs that produce artifacts yet.
        "preserve_artifact" => return Err(err("not_found")),
        "replace" | "trash" | "restore" | "update_task" => {
            let id = opt_str(intent, "id").ok_or_else(|| err("invalid"))?.to_owned();
            let record = get_record(&tx, &id).map_err(sql_failed)?.ok_or_else(|| err("not_found"))?;
            if kind != "update_task" {
                let expected = opt_str(intent, "expected_revision").ok_or_else(|| err("invalid"))?;
                if opt_str(&record, "revision") != Some(expected) {
                    return Err(err("conflict"));
                }
            }
            let next = record["revision"].as_str().and_then(|r| r.parse::<i64>().ok()).and_then(|n| n.checked_add(1)).ok_or_else(|| err("capacity"))?;
            let is_trashed = record["trashed"].as_bool().unwrap_or(false);
            let mut draft = record["draft"].clone();
            let created = record["created_at"].as_str().and_then(|c| c.parse::<i64>().ok()).unwrap_or(now);
            let trashed = match kind {
                "replace" => {
                    let mut replacement = intent.get("draft").cloned().ok_or_else(|| err("invalid"))?;
                    normalize(&mut replacement);
                    let same_kind = opt_str(&replacement["content"], "kind") == opt_str(&draft["content"], "kind");
                    if is_trashed || !same_kind {
                        return Err(err("conflict"));
                    }
                    if !validate_draft(&replacement) {
                        return Err(err("invalid"));
                    }
                    draft = replacement;
                    false
                }
                "update_task" => {
                    if is_trashed {
                        return Err(err("conflict"));
                    }
                    if opt_str(&draft["content"], "kind") != Some("task") {
                        return Err(err("invalid"));
                    }
                    let set = intent.get("set").and_then(Value::as_array).ok_or_else(|| err("invalid"))?;
                    let expect = intent.get("expect").and_then(Value::as_array).cloned().unwrap_or_default();
                    if set.len() > 16 || expect.len() > 16 {
                        return Err(err("invalid"));
                    }
                    if !expect.iter().all(|f| holds(&draft, f)) {
                        return Err(err("conflict"));
                    }
                    let mut next_draft = draft.clone();
                    for field in set {
                        if !apply_field(&mut next_draft, field) {
                            return Err(err("invalid"));
                        }
                    }
                    normalize(&mut next_draft);
                    if !validate_draft(&next_draft) {
                        return Err(err("invalid"));
                    }
                    draft = next_draft;
                    false
                }
                "trash" => true,
                _ => false,
            };
            (id, draft, next, created, trashed)
        }
        _ => return Err(err("invalid")),
    };
    if opt_str(&draft["content"], "kind") == Some("task") {
        if let Some(list) = draft.pointer("/content/details/list").and_then(Value::as_str) {
            let exists: bool = tx
                .query_row("SELECT EXISTS(SELECT 1 FROM task_lists WHERE id=?1 AND deleted=0)", [list], |r| r.get(0))
                .map_err(sql_failed)?;
            if !exists {
                return Err(err("not_found"));
            }
        }
        // Completion time is native: stamped when a task becomes done, kept
        // while it stays done, cleared when it reopens.
        let done = opt_str(&draft["content"], "status") == Some("done");
        let previous = get_record(&tx, &id).map_err(sql_failed)?;
        let stamp = if done {
            match previous.as_ref().and_then(|r| {
                (opt_str(&r["draft"]["content"], "status") == Some("done"))
                    .then(|| r.pointer("/draft/content/details/completed_at").cloned())
                    .flatten()
            }) {
                Some(Value::String(s)) => json!(s),
                _ => json!(now.to_string()),
            }
        } else {
            Value::Null
        };
        draft["content"]["details"]["completed_at"] = stamp;
    }
    let related: Vec<String> = draft["related"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    for other in related {
        if other != id {
            let exists: bool = tx
                .query_row("SELECT EXISTS(SELECT 1 FROM user_resources WHERE id=?1)", [&other], |r| r.get(0))
                .map_err(sql_failed)?;
            if !exists {
                return Err(err("not_found"));
            }
        }
    }
    write_row(&tx, &id, revision, created, trashed, &draft).map_err(|_| err("outcome_unknown"))?;
    tx.execute(
        "INSERT INTO user_resource_receipts(request_id,digest,resource_id,revision,retained) VALUES(?1,?2,?3,?4,?5)",
        params![request_id, digest, id, revision, retained_receipt],
    )
    .map_err(|_| err("outcome_unknown"))?;
    let record = get_record(&tx, &id).map_err(sql_failed)?.ok_or_else(|| err("outcome_unknown"))?;
    tx.commit().map_err(|_| err("outcome_unknown"))?;
    let change_kind = match opt_str(&draft["content"], "kind") {
        Some("object") => "object",
        Some("media") => "media",
        _ => "task",
    };
    events.push(change(profile, change_kind, &id, revision));
    Ok(json!({ "kind": "applied", "request_id": request_id, "applied_revision": revision.to_string(), "record": record }))
}

fn mutate_list(
    conn: &mut Connection,
    profile: &str,
    request_id: &str,
    command: &Value,
    intent: &Value,
    events: &mut Vec<(String, Value)>,
) -> Result<Value, Value> {
    let digest = digest_of(command);
    let tx = conn.transaction().map_err(sql_failed)?;
    let receipt: Option<(String, String)> = tx
        .query_row("SELECT digest,list_id FROM task_list_receipts WHERE request_id=?1", [request_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .map_err(sql_failed)?;
    if let Some((previous, id)) = receipt {
        if previous != digest {
            return Err(err("conflict"));
        }
        let list = read_list(&tx, &id).map_err(sql_failed)?;
        return Ok(json!({ "kind": "task_list_applied", "request_id": request_id, "list": list }));
    }
    let receipts: i64 = tx.query_row("SELECT count(*) FROM task_list_receipts", [], |r| r.get(0)).map_err(sql_failed)?;
    if receipts >= 100_000 {
        return Err(err("capacity"));
    }
    let title_of = |v: &Value| -> Result<String, Value> {
        let t = opt_str(v, "title").map(str::trim).unwrap_or("");
        if t.is_empty() || t.len() > 256 || t.chars().any(char::is_control) {
            return Err(err("invalid"));
        }
        Ok(t.to_owned())
    };
    let (id, retained) = match opt_str(intent, "kind") {
        Some("create_task_list") => {
            let title = title_of(intent)?;
            let count: i64 = tx.query_row("SELECT count(*) FROM task_lists WHERE deleted=0", [], |r| r.get(0)).map_err(sql_failed)?;
            if count >= MAX_LISTS {
                return Err(err("capacity"));
            }
            let id = new_id();
            tx.execute("INSERT INTO task_lists(id,title,revision,deleted) VALUES(?1,?2,1,0)", params![id, title]).map_err(sql_failed)?;
            (id, true)
        }
        Some(which @ ("rename_task_list" | "delete_task_list")) => {
            let id = opt_str(intent, "id").ok_or_else(|| err("invalid"))?.to_owned();
            let expected = opt_str(intent, "expected_revision").ok_or_else(|| err("invalid"))?;
            let current = read_list(&tx, &id).optional().map_err(sql_failed)?.ok_or_else(|| err("not_found"))?;
            if opt_str(&current, "revision") != Some(expected) || current["deleted"].as_bool() == Some(true) {
                return Err(err("conflict"));
            }
            let next = expected.parse::<i64>().ok().and_then(|n| n.checked_add(1)).ok_or_else(|| err("capacity"))?;
            if which == "rename_task_list" {
                let title = title_of(intent)?;
                tx.execute("UPDATE task_lists SET title=?2,revision=?3 WHERE id=?1", params![id, title, next]).map_err(sql_failed)?;
            } else {
                // Removing a list keeps every task, trashed ones included, and
                // moves them to the inbox in the same transaction.
                tx.execute(
                    "UPDATE user_resources SET task_list=NULL,task_inbox=1,revision=revision+1,updated_at=?2,body=json_set(body,'$.content.details.list',NULL,'$.content.details.inbox',json('true')) WHERE task_list=?1",
                    params![id, now_secs()],
                )
                .map_err(sql_failed)?;
                tx.execute("UPDATE task_lists SET deleted=1,revision=?2 WHERE id=?1", params![id, next]).map_err(sql_failed)?;
            }
            (id, false)
        }
        _ => return Err(err("invalid")),
    };
    tx.execute(
        "INSERT INTO task_list_receipts(request_id,digest,list_id,retained) VALUES(?1,?2,?3,?4)",
        params![request_id, digest, id, retained],
    )
    .map_err(|_| err("outcome_unknown"))?;
    let list = read_list(&tx, &id).map_err(sql_failed)?;
    tx.commit().map_err(|_| err("outcome_unknown"))?;
    events.push(change(profile, "task_list", &id, list["revision"].as_str().and_then(|r| r.parse().ok()).unwrap_or(0)));
    Ok(json!({ "kind": "task_list_applied", "request_id": request_id, "list": list }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> WorkStore {
        WorkStore::open_memory(std::path::Path::new("/nonexistent"), std::path::Path::new("/nonexistent")).unwrap()
    }

    fn task_draft(title: &str) -> Value {
        json!({ "title": title, "pinned": false, "related": [], "content": {
            "kind": "task", "description": "", "due_date": "2026-12-08", "details": {} } })
    }

    fn create(store: &WorkStore, request: &str, title: &str) -> Value {
        let call = json!({ "kind": "mutate", "command": { "version": 1, "request_id": request,
            "intent": { "kind": "create", "draft": task_draft(title) } } });
        store.resource_call("p", &call).value["response"].clone()
    }

    #[test]
    fn create_is_idempotent_and_lists() {
        let store = store();
        let first = create(&store, "r1", "Buy milk");
        assert_eq!(first["kind"], "applied");
        let again = create(&store, "r1", "Buy milk");
        assert_eq!(again["record"]["id"], first["record"]["id"]);
        assert_eq!(create(&store, "r1", "Other")["error"], "conflict");
        let page = store.resource_call("p", &json!({ "kind": "list_tasks", "query": {
            "view": "today", "today": "2026-12-08", "search": "", "after": null, "limit": 10 } }));
        assert_eq!(page.value["response"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(page.value["response"]["counts"]["today"], 1);
    }

    #[test]
    fn update_done_stamps_and_conflicts_on_expect() {
        let store = store();
        let made = create(&store, "r2", "Ship");
        let id = made["record"]["id"].as_str().unwrap().to_owned();
        let done = json!({ "kind": "mutate", "command": { "version": 1, "request_id": "r3",
            "intent": { "kind": "update_task", "id": id, "set": [{ "field": "status", "value": "done" }],
            "expect": [{ "field": "status", "value": "open" }] } } });
        let reply = store.resource_call("p", &done).value["response"].clone();
        assert_eq!(reply["record"]["draft"]["content"]["completed"], true);
        assert!(reply["record"]["draft"]["content"]["details"]["completed_at"].is_string());
        let stale = json!({ "kind": "mutate", "command": { "version": 1, "request_id": "r4",
            "intent": { "kind": "update_task", "id": id, "set": [{ "field": "title", "value": "x" }],
            "expect": [{ "field": "status", "value": "open" }] } } });
        assert_eq!(store.resource_call("p", &stale).value["response"]["error"], "conflict");
    }
}
