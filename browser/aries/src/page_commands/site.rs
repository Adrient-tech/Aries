//! Site commands from the built-in pages: saved site permissions and the
//! permission prompt, downloads, per-site zoom, the ad blocker, favicon probe
//! and browsing data. Shapes are listed in `.agents/design/page-commands.md`.

use serde_json::{Value, json};

use super::Answer;
use crate::browser::{
    permission_prompt::{self, Decision, PermissionKind, PromptDecision},
    site_panel,
};
use crate::content_blocking;
use crate::downloads::{self, Download, DownloadCommand, DownloadState};

/// Largest page of downloads one `list` call returns.
const MAX_PAGE: usize = 200;

fn accepted() -> Value {
    json!({ "operation_id": null, "accepted": true })
}

fn rejected() -> Value {
    json!({ "operation_id": null, "accepted": false })
}

fn arg<'a>(args: &'a Value, key: &str) -> Result<&'a Value, String> {
    args.get(key).ok_or_else(|| format!("missing argument: {key}"))
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    arg(args, key)?
        .as_str()
        .ok_or_else(|| format!("{key} must be a string"))
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    Some(match command {
        "site_permissions" => site_permissions(args),
        "site_permission_set" => site_permission_set(args),
        "page_permission_card_host" => {
            let available = args.get("available").and_then(Value::as_bool).unwrap_or(false);
            permission_prompt::set_card_host(available);
            Ok(Value::Null)
        }
        "page_permission_respond" => page_permission_respond(args),
        "download_call" => download_call(args),
        // Aries has no system folder-access gate to open; the page then hides the link.
        "download_open_access_settings" => Ok(Value::Bool(false)),
        "zoom_call" => arg(args, "call").and_then(site_panel::zoom_call),
        "browsing_data_call" => arg(args, "call").and_then(site_panel::browsing_data),
        "favicon_probe" => favicon_probe(args),
        "blocker_status" => Ok(content_blocking::status_view()),
        "blocker_stats" => Ok(content_blocking::stats_view()),
        "blocker_refresh_sources" => Ok(if content_blocking::refresh_sources() {
            accepted()
        } else {
            rejected()
        }),
        "blocker_retry" => str_arg(args, "failedGeneration").map(|generation| {
            if content_blocking::retry(generation) { accepted() } else { rejected() }
        }),
        "blocker_site_change" => {
            let context = arg(args, "context");
            let action = arg(args, "action");
            match (context, action) {
                (Ok(context), Ok(action)) => content_blocking::site_change(context, action)
                    .map(|done| if done { accepted() } else { rejected() }),
                (Err(error), _) | (_, Err(error)) => Err(error),
            }
        }
        "blocker_picker" => match (arg(args, "context"), arg(args, "action")) {
            (Ok(context), Ok(action)) => content_blocking::picker(context, action),
            (Err(error), _) | (_, Err(error)) => Err(error),
        },
        _ => return None,
    })
}

// --- permissions ----------------------------------------------------------

fn site_permissions(args: &Value) -> Result<Value, String> {
    let origin = args.get("origin").and_then(Value::as_str);
    if let Some(origin) = origin
        && permission_prompt::origin_of(origin).as_deref() != Some(origin)
    {
        return Err("origin must look like https://host".into());
    }
    Ok(permission_prompt::site_permissions_view(origin))
}

fn site_permission_set(args: &Value) -> Result<Value, String> {
    let origin = str_arg(args, "origin")?;
    let kind = PermissionKind::from_name(str_arg(args, "kind")?)
        .filter(|kind| PermissionKind::PAGE_KINDS.contains(kind))
        .ok_or("unknown permission kind")?;
    let decision = match args.get("decision") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if name == "allow" => Some(Decision::Allow),
        Some(Value::String(name)) if name == "block" => Some(Decision::Block),
        Some(_) => return Err("decision must be allow, block or null".into()),
    };
    let scheme = args.get("scheme").and_then(Value::as_str).filter(|s| s.len() < 64);
    permission_prompt::set_decision(origin, kind, decision, scheme)?;
    Ok(accepted())
}

fn page_permission_respond(args: &Value) -> Result<Value, String> {
    let item = str_arg(args, "itemId")?;
    let request = str_arg(args, "requestId")?;
    let decision = PromptDecision::parse(str_arg(args, "decision")?).ok_or("unknown decision")?;
    Ok(if permission_prompt::respond(item, request, decision) {
        accepted()
    } else {
        rejected()
    })
}

// --- downloads ------------------------------------------------------------

fn state_name(entry: &Download) -> &'static str {
    match &entry.state {
        DownloadState::Downloading if entry.paused => "paused",
        DownloadState::Downloading if entry.received == 0 => "pending",
        DownloadState::Downloading => "receiving",
        DownloadState::Complete(_) => "completed",
        DownloadState::Held(_) => "held",
        DownloadState::Canceled => "cancelled",
        DownloadState::Failed(_) => "failed",
    }
}

/// Ids are zero padded so the page's text sort puts newer downloads first.
fn id_text(id: u64) -> String {
    format!("{id:012}")
}

fn view(entry: &Download) -> Value {
    let error = match &entry.state {
        DownloadState::Failed(_) => Some("network"),
        DownloadState::Canceled => Some("cancelled"),
        _ => None,
    };
    json!({
        "id": id_text(entry.id),
        "revision": format!("{:012}", entry.revision),
        "created_at": entry.created.to_string(),
        "filename": entry.name,
        "source": entry.source,
        "state": state_name(entry),
        "received": entry.received.to_string(),
        "total": entry.total.map(|total| total.to_string()),
        "error": error,
        "insecure": entry.insecure,
    })
}

fn cleanup() -> Value {
    json!({ "running": false, "error": null })
}

fn entry_path(entry: &Download) -> Option<std::path::PathBuf> {
    match &entry.state {
        DownloadState::Complete(path) => Some(path.clone()),
        _ => None,
    }
}

fn download_call(args: &Value) -> Result<Value, String> {
    let call = arg(args, "call")?;
    let kind = call
        .get("kind")
        .and_then(Value::as_str)
        .ok_or("call.kind is missing")?;
    let error = |name: &str| Ok(json!({ "kind": "error", "error": name }));
    let Some(client) = downloads::client() else {
        return error("unavailable");
    };
    let entries = client.entries.borrow().clone();
    let id_of = |call: &Value| -> Option<u64> {
        call.get("id")
            .and_then(Value::as_str)
            .and_then(|id| id.parse::<u64>().ok())
    };
    let find = |id: u64| entries.iter().find(|entry| entry.id == id);
    match kind {
        "updates" => Ok(json!({
            "kind": "updates",
            "entries": entries.iter().take(MAX_PAGE).map(view).collect::<Vec<_>>(),
            "removed": downloads::recently_removed().into_iter().map(id_text).collect::<Vec<_>>(),
            "cleanup": cleanup(),
        })),
        "list" => {
            let limit = call
                .get("limit")
                .and_then(Value::as_u64)
                .map_or(50, |limit| (limit as usize).clamp(1, MAX_PAGE));
            let before = call
                .get("before")
                .and_then(Value::as_str)
                .and_then(|before| before.parse::<u64>().ok());
            // Newest first; the cursor is exclusive.
            let mut sorted: Vec<&Download> = entries
                .iter()
                .filter(|entry| before.is_none_or(|before| entry.id < before))
                .collect();
            sorted.sort_by(|a, b| b.id.cmp(&a.id));
            let more = sorted.len() > limit;
            sorted.truncate(limit);
            let next = more.then(|| sorted.last().map(|entry| id_text(entry.id))).flatten();
            Ok(json!({
                "kind": "page",
                "entries": sorted.into_iter().map(view).collect::<Vec<_>>(),
                "next": next,
                "supported": true,
                "cleanup": cleanup(),
            }))
        }
        "retry_cleanup" => Ok(json!({ "kind": "accepted" })),
        "cancel" | "pause" | "resume" | "keep" | "discard" | "forget" => {
            let Some(id) = id_of(call) else {
                return error("invalid");
            };
            let Some(entry) = find(id) else {
                return error("invalid");
            };
            let command = match kind {
                "cancel" => DownloadCommand::Cancel(id),
                "pause" => DownloadCommand::Pause(id),
                "resume" => DownloadCommand::Resume(id),
                "keep" if matches!(entry.state, DownloadState::Held(_)) => DownloadCommand::Keep(id),
                "discard" if matches!(entry.state, DownloadState::Held(_)) => {
                    DownloadCommand::Discard(id)
                }
                "forget" => DownloadCommand::Remove(id),
                _ => return error("invalid"),
            };
            client.send(command);
            Ok(json!({ "kind": "accepted" }))
        }
        "open" | "reveal" => {
            let Some(path) = id_of(call).and_then(find).and_then(entry_path) else {
                return error("missing_file");
            };
            if !path.is_file() {
                return error("missing_file");
            }
            let result = if kind == "open" {
                downloads::open_path(&path)
            } else {
                downloads::reveal_path(&path)
            };
            match result {
                Ok(()) => Ok(json!({ "kind": "applied" })),
                Err(_) => error("unavailable"),
            }
        }
        "clear" => {
            client.send(DownloadCommand::Clear);
            Ok(json!({ "kind": "accepted" }))
        }
        "preferences" => {
            let preferences = downloads::preferences();
            Ok(json!({
                "kind": "preferences",
                "preferences": {
                    "ask_destination": preferences.ask_destination,
                    "directory": preferences.directory.map(|d| d.to_string_lossy().into_owned()),
                    "directory_identity": null,
                },
                "supported": true,
                "site_downloads_require_confirmation": false,
            }))
        }
        "choose_directory" => match downloads::choose_directory() {
            Ok(Some(directory)) => {
                let mut preferences = downloads::preferences();
                preferences.directory = Some(directory);
                match downloads::save_preferences(&preferences) {
                    Ok(()) => Ok(json!({ "kind": "applied" })),
                    Err(_) => error("storage"),
                }
            }
            Ok(None) => error("cancelled"),
            Err(_) => error("unsupported"),
        },
        "set_ask_destination" => {
            let enabled = call.get("enabled").and_then(Value::as_bool).unwrap_or(false);
            let mut preferences = downloads::preferences();
            preferences.ask_destination = enabled;
            match downloads::save_preferences(&preferences) {
                Ok(()) => Ok(json!({ "kind": "applied" })),
                Err(_) => error("storage"),
            }
        }
        _ => error("invalid"),
    }
}

// --- favicons -------------------------------------------------------------

/// True when every origin is a plain `http(s)` origin. The page uses the
/// answer to decide whether to ask for icons; Aries serves them from the
/// address of each origin, so only malformed input is refused.
fn favicon_probe(args: &Value) -> Result<Value, String> {
    let origins = arg(args, "origins")?
        .as_array()
        .ok_or("origins must be a list")?;
    if origins.len() > 256 {
        return Ok(Value::Bool(false));
    }
    let all_valid = origins.iter().all(|origin| {
        origin
            .as_str()
            .is_some_and(|origin| permission_prompt::origin_of(origin).as_deref() == Some(origin))
    });
    Ok(Value::Bool(all_valid))
}
