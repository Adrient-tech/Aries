//! Page commands for extensions: `web_extension_*` and
//! `extension_action_invoke` (T10). See `page_commands/mod.rs`.
//!
//! The backend is `crate::extensions` (the `aries-webext` crate). Shapes
//! follow the upstream UI's bindings (`WebExtensionView`,
//! `WebExtensionReview`, `OperationAdmission`). Handlers run on a page-server
//! thread; downloads block that thread, which only delays that one page call.

use serde_json::{Value, json};

use super::Answer;
use crate::extensions::{self, Manager};

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing argument {key}"))
}

fn manager() -> Result<&'static Manager, String> {
    extensions::manager().ok_or_else(|| "extensions are unavailable".to_owned())
}

/// Returns `None` for commands this area does not own.
pub fn handle(command: &str, args: &Value) -> Answer {
    let result = match command {
        "web_extension_list" => manager().map(|m| Value::Array(m.views())),
        "web_extension_prepare" => prepare(args),
        "web_extension_prepare_file" => text(args, "path")
            .and_then(|path| Ok(Manager::review_json(&manager()?.prepare_path(path)?))),
        "web_extension_choose_file" => choose_file(args),
        "web_extension_review_update" => review_update(args),
        "web_extension_confirm" => confirm(args),
        "web_extension_cancel" => text(args, "reviewId").and_then(|review| {
            manager()?.repo().cancel(review);
            Ok(Value::Null)
        }),
        "web_extension_set_enabled" => (|| -> Result<Value, String> {
            let enabled = args.get("enabled").and_then(Value::as_bool).ok_or("missing argument enabled")?;
            manager()?.set_enabled(text(args, "id")?, enabled)?;
            Ok(Value::Null)
        })(),
        "web_extension_set_pinned" => (|| -> Result<Value, String> {
            let pinned = args.get("pinned").and_then(Value::as_bool).ok_or("missing argument pinned")?;
            let manager = manager()?;
            manager.repo().set_pinned(text(args, "id")?, pinned).map_err(|e| e.to_string())?;
            manager.changed();
            Ok(Value::Null)
        })(),
        "web_extension_set_access" => set_access(args),
        "web_extension_answer_access" => answer_access(args),
        "web_extension_uninstall" => text(args, "id").and_then(|id| {
            manager()?.uninstall(id)?;
            Ok(Value::Null)
        }),
        "web_extension_open_options" => text(args, "id").and_then(open_options),
        "web_extension_retry" => text(args, "installId").and_then(|id| {
            let manager = manager()?;
            manager.repo().set_error(id, None);
            manager.set_enabled(id, true)?;
            Ok(Value::Null)
        }),
        "web_extension_store_button" => store_button(args),
        "extension_action_invoke" => text(args, "installId").and_then(|id| {
            let accepted = manager()?.invoke_action(id).is_ok();
            Ok(json!({"operation_id": Value::Null, "accepted": accepted}))
        }),
        _ => return None,
    };
    Some(result)
}

/// `web_extension_prepare {tabId}`: the tab shows a Web Store listing. A
/// pasted listing address or a bare extension ID is accepted in its place.
fn prepare(args: &Value) -> Result<Value, String> {
    let manager = manager()?;
    let tab = text(args, "tabId")?;
    let id = manager
        .resolve_listing(tab)
        .or_else(|| {
            let window = manager.window()?;
            let number = window.tab_number(tab)?;
            let url = window.tabs().into_iter().find(|t| t.id == number)?.url;
            manager.resolve_listing(&url)
        })
        .ok_or("this tab is not a Chrome Web Store listing")?;
    Ok(Manager::review_json(&manager.prepare_store_id(&id)?))
}

fn choose_file(args: &Value) -> Result<Value, String> {
    let folder = args.get("folder").and_then(Value::as_bool).unwrap_or(false);
    let manager = manager()?;
    let window = manager.window().ok_or("no window to show the file picker")?;
    // Cancelling the picker is not an error: the page expects null.
    let Some(path) = window.choose_file(folder) else {
        return Ok(Value::Null);
    };
    let review = manager.prepare_path(&path.to_string_lossy())?;
    Ok(Manager::review_json(&review))
}

fn review_update(args: &Value) -> Result<Value, String> {
    let manager = manager()?;
    let id = text(args, "id")?;
    let record = manager.repo().get(id).ok_or("unknown extension")?;
    if record.from_file {
        return Err("extensions installed from a file have no store to update from".to_owned());
    }
    let newer = manager
        .repo()
        .newer_in_store(id)
        .ok_or("no newer version in the Chrome Web Store")?;
    let parsed = aries_webext::ExtensionId::parse(id).ok_or("bad extension id")?;
    let review = manager.prepare_store_id(&parsed)?;
    manager.repo().set_held_update(id, Some(newer));
    Ok(Manager::review_json(&review))
}

fn confirm(args: &Value) -> Result<Value, String> {
    manager()?.confirm(text(args, "id")?, text(args, "reviewId")?)?;
    Ok(Value::Null)
}

fn set_access(args: &Value) -> Result<Value, String> {
    let sites: Vec<String> = args
        .get("sites")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let manager = manager()?;
    manager
        .repo()
        .set_access(text(args, "id")?, text(args, "mode")?, &sites)
        .map_err(|e| e.to_string())?;
    manager.changed();
    Ok(Value::Null)
}

/// `web_extension_answer_access {request, allowed}`: a granted request adds
/// its site patterns to the extension's allowed sites and keeps them.
fn answer_access(args: &Value) -> Result<Value, String> {
    let allowed = args.get("allowed").and_then(Value::as_bool).unwrap_or(false);
    if !allowed {
        return Ok(Value::Null);
    }
    let request = args.get("request").ok_or("missing argument request")?;
    let id = request
        .get("extension_id")
        .and_then(Value::as_str)
        .ok_or("the request names no extension")?;
    let manager = manager()?;
    let record = manager.repo().get(id).ok_or("unknown extension")?;
    let mut sites = record.sites.clone();
    for pattern in request.get("patterns").and_then(Value::as_array).into_iter().flatten() {
        if let Some(pattern) = pattern.as_str()
            && !sites.iter().any(|s| s == pattern)
        {
            sites.push(pattern.to_owned());
        }
    }
    manager
        .repo()
        .set_access(id, "sites", &sites)
        .map_err(|e| e.to_string())?;
    manager.changed();
    Ok(Value::Null)
}

fn open_options(id: &str) -> Result<Value, String> {
    let manager = manager()?;
    let url = manager
        .host()
        .options_url(id)
        .ok_or("this extension has no options page")?;
    let window = manager.window().ok_or("no window")?;
    window.open_tab(&url, true).ok_or("could not open the options page")?;
    Ok(Value::Null)
}

/// `web_extension_store_button {tabId, extensionId, state, label}`.
fn store_button(args: &Value) -> Result<Value, String> {
    let manager = manager()?;
    let window = manager.window().ok_or("no window")?;
    let number = window
        .tab_number(text(args, "tabId")?)
        .ok_or("unknown tab")?;
    let shown = manager.show_store_button(
        number,
        text(args, "extensionId")?,
        text(args, "state")?,
        text(args, "label")?,
    );
    Ok(Value::Bool(shown))
}
