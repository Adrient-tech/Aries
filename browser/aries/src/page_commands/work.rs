//! Page commands for Notes, Tasks, Time and the Work board.
//!
//! The data lives in the `aries-work` crate (ported from the upstream UI's notes,
//! store, time and voice code, MPL-2.0); this file routes page commands to it
//! and pushes the events the pages listen for.
//!
//! Handled here: `note_call`, `resource_call`, `time_call`, `media_import`,
//! `media_player`, `voice_*`, and the Work board data commands `work_call`,
//! `work_operation`, `work_operation_status`, `work_activity`, `work_running`.
//! Models, keys, connections, skills and memory (`work_models` and friends)
//! belong to `ai.rs`.

use std::sync::{Arc, OnceLock};

use aries_work::voice::{Emit, Voice};
use aries_work::{Outcome, WorkStore};
use serde_json::{Value, json};

use super::Answer;

/// The store, opened on first use. A failed open is kept and reported on
/// every call instead of retried in a loop.
fn store() -> Result<&'static WorkStore, String> {
    static STORE: OnceLock<Result<WorkStore, String>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let dir = crate::settings::config_dir();
            WorkStore::open(&dir.join("work"), &dir.join("notes"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn voice() -> &'static Voice {
    static VOICE: OnceLock<Voice> = OnceLock::new();
    VOICE.get_or_init(|| {
        let emit: Emit = Arc::new(|name, payload| {
            if let Some(pages) = crate::internal_pages::global() {
                pages.emit(name, payload);
            }
        });
        Voice::new(crate::settings::config_dir().join("voice"), emit)
    })
}

fn emit_all(events: Vec<(String, Value)>) {
    if let Some(pages) = crate::internal_pages::global() {
        for (name, payload) in events {
            pages.emit(&name, payload);
        }
    }
}

fn finish(outcome: Outcome) -> Result<Value, String> {
    emit_all(outcome.events);
    Ok(outcome.value)
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key).and_then(Value::as_str).ok_or_else(|| format!("missing argument: {key}"))
}

fn json_arg<'a>(args: &'a Value, key: &str) -> Result<&'a Value, String> {
    args.get(key).ok_or_else(|| format!("missing argument: {key}"))
}

// The browser feeds time tracking through these. They are no-ops when the
// store cannot open.

/// Adds `duration_ms` of time on `site` that ended now.
#[allow(dead_code)]
pub fn record_browse_time(site: &str, duration_ms: i64) {
    if let Ok(store) = store() {
        store.record_time(Some(site), aries_work::time::local_ms(aries_work::ids::now_ms()), duration_ms);
    }
}

/// Adds `duration_ms` of time in Work that ended now.
#[allow(dead_code)]
pub fn record_work_time(duration_ms: i64) {
    if let Ok(store) = store() {
        store.record_time(None, aries_work::time::local_ms(aries_work::ids::now_ms()), duration_ms);
    }
}

/// Counts one coming to `site` (not a return to it).
#[allow(dead_code)]
pub fn record_site_open(site: &str) {
    if let Ok(store) = store() {
        store.record_open(site, aries_work::time::local_ms(aries_work::ids::now_ms()));
    }
}

/// Records a finished focus session.
#[allow(dead_code)]
pub fn record_focus_session(start_utc_ms: i64, focused_ms: i64, completed: bool) {
    if let Ok(store) = store() {
        store.record_focus(start_utc_ms, focused_ms, completed);
    }
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    Some(match command {
        "note_call" => (|| {
            let profile = str_arg(args, "expectedProfile")?;
            finish(store()?.note_call(profile, json_arg(args, "call")?))
        })(),
        "resource_call" => (|| {
            let profile = str_arg(args, "expectedProfile")?;
            finish(store()?.resource_call(profile, json_arg(args, "call")?))
        })(),
        "time_call" => (|| {
            str_arg(args, "expectedProfile")?;
            Ok(store()?.time_call(json_arg(args, "call")?))
        })(),
        "media_import" => (|| {
            let profile = str_arg(args, "expectedProfile")?;
            finish(store()?.media_import(profile))
        })(),
        // Aries has no per-tab media session yet, so there is nothing to
        // control: the action is not admitted.
        "media_player" => Ok(json!({ "operation_id": null, "accepted": false })),
        "voice_status" => Ok(voice().status()),
        "voice_choose_engine" => Ok(voice().choose_engine(args.get("engine").and_then(Value::as_str))),
        "voice_choose_language" => Ok(voice().choose_language(args.get("language").and_then(Value::as_str))),
        "voice_start" => str_arg(args, "request").map(|r| voice().start(r)),
        "voice_stop" => args
            .get("take")
            .and_then(Value::as_u64)
            .map(|t| Value::Bool(voice().stop(t)))
            .ok_or_else(|| "missing argument: take".to_owned()),
        "voice_cancel" => str_arg(args, "request")
            .map(|r| Value::Bool(voice().cancel(r, args.get("take").and_then(Value::as_u64)))),
        // There is no system privacy panel for the microphone to open.
        "voice_open_privacy" => Ok(Value::Bool(false)),
        "work_call" => (|| {
            let profile = str_arg(args, "expectedProfile")?;
            finish(store()?.work_call(profile, json_arg(args, "call")?))
        })(),
        "work_operation" => (|| {
            let profile = str_arg(args, "expectedProfile")?;
            Ok(store()?.work_operation(profile, str_arg(args, "operation")?))
        })(),
        "work_operation_status" => (|| {
            let profile = str_arg(args, "expectedProfile")?;
            Ok(store()?.work_operation_status(profile, str_arg(args, "operation")?))
        })(),
        "work_activity" => (|| {
            let profile = str_arg(args, "expectedProfile")?;
            Ok(store()?.work_activity(profile, str_arg(args, "work")?))
        })(),
        // No Work run exists in Aries until the agent runtime drives one.
        "work_running" => Ok(Value::Bool(false)),
        _ => return None,
    })
}
