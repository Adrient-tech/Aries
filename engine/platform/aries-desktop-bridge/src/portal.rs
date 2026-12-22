//! xdg-desktop-portal dialogs: file pickers (`FileChooser`) and the screen
//! colour picker (`Screenshot.PickColor`, used by EyeDropper). The portal shows
//! the desktop's own dialog, so the page never sees paths the user did not pick.
//!
//! The calls block until the user answers, so callers must run them on a worker
//! thread (the renderer does). The dialog has no parent window handle yet; the
//! desktop places it itself. A parent can be added with `WindowIdentifier`
//! later without changing this API.

use crate::error::{Error, ErrorKind, Result};
use ashpd::desktop::{
    file_chooser::{FileFilter, SelectedFiles},
    Color,
};
use serde_json::{Value, json};

fn map_error(error: ashpd::Error) -> Error {
    match error {
        ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled) => Error::cancelled("The user closed the dialog"),
        ashpd::Error::NoResponse => Error::cancelled("The dialog gave no answer"),
        other => {
            let text = other.to_string();
            let kind = if text.contains("ServiceUnknown") || text.contains("NameHasNoOwner") { ErrorKind::Unavailable } else { ErrorKind::Failed };
            Error::new(kind, text)
        }
    }
}

fn filters_from(args: &Value) -> Vec<FileFilter> {
    let mut filters = Vec::new();
    let Some(list) = args.get("filters").and_then(Value::as_array) else { return filters };
    for item in list {
        let label = item.get("label").and_then(Value::as_str).unwrap_or("Files");
        let mut filter = FileFilter::new(label);
        let mut any = false;
        for mime in item.get("mimes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            filter = filter.mimetype(mime);
            any = true;
        }
        for glob in item.get("globs").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            filter = filter.glob(glob);
            any = true;
        }
        if any {
            filters.push(filter);
        }
    }
    filters
}

fn paths_of(files: &SelectedFiles) -> Vec<String> {
    files
        .uris()
        .iter()
        .filter_map(|uri| uri.as_str().strip_prefix("file://").map(|rest| percent_encoding::percent_decode_str(rest).decode_utf8_lossy().into_owned()))
        .collect()
}

/// `args`: title, multiple, directory, filters [{label, mimes[], globs[]}], startIn (path).
/// Returns `{ paths: [..] }`.
pub fn open(args: &Value) -> Result<Value> {
    let title = args.get("title").and_then(Value::as_str).unwrap_or("Open").to_owned();
    let multiple = args.get("multiple").and_then(Value::as_bool).unwrap_or(false);
    let directory = args.get("directory").and_then(Value::as_bool).unwrap_or(false);
    let filters = if directory { Vec::new() } else { filters_from(args) };
    let start = args.get("startIn").and_then(Value::as_str).map(str::to_owned);
    let files = async_io::block_on(async move {
        let mut request = SelectedFiles::open_file().title(title.as_str()).modal(true).multiple(multiple).directory(directory).filters(filters);
        if let Some(start) = start.as_deref() {
            request = request.current_folder::<&str>(Some(start)).map_err(|error| Error::invalid(error.to_string()))?;
        }
        let response = request.send().await.map_err(map_error)?;
        response.response().map_err(map_error)
    })?;
    Ok(json!({ "paths": paths_of(&files) }))
}

/// `args`: title, suggestedName, filters, startIn. Returns `{ paths: [path] }`.
/// The file may not exist yet; the caller creates it on first write.
pub fn save(args: &Value) -> Result<Value> {
    let title = args.get("title").and_then(Value::as_str).unwrap_or("Save").to_owned();
    let name = args.get("suggestedName").and_then(Value::as_str).unwrap_or("").to_owned();
    let filters = filters_from(args);
    let start = args.get("startIn").and_then(Value::as_str).map(str::to_owned);
    let files = async_io::block_on(async move {
        let mut request = SelectedFiles::save_file().title(title.as_str()).modal(true).filters(filters);
        if !name.is_empty() {
            request = request.current_name(name.as_str());
        }
        if let Some(start) = start.as_deref() {
            request = request.current_folder::<&str>(Some(start)).map_err(|error| Error::invalid(error.to_string()))?;
        }
        let response = request.send().await.map_err(map_error)?;
        response.response().map_err(map_error)
    })?;
    Ok(json!({ "paths": paths_of(&files) }))
}

/// EyeDropper: the desktop shows its colour picker. Returns `{ sRGBHex }`.
pub fn pick_color() -> Result<Value> {
    let color = async_io::block_on(async {
        let request = Color::pick().send().await.map_err(map_error)?;
        request.response().map_err(map_error)
    })?;
    let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Ok(json!({ "sRGBHex": format!("#{:02x}{:02x}{:02x}", channel(color.red()), channel(color.green()), channel(color.blue())) }))
}
