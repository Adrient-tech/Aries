//! The desktop (system) clipboard, for the async Clipboard API.
//!
//! Wayland sessions use `wl-copy` / `wl-paste` (wl-clipboard); X11 sessions use
//! `xclip`. One MIME type is written per call, because neither tool can offer
//! several targets from one invocation. When a page writes both text/plain and
//! text/html, text/plain wins so a paste into any text field works.

use crate::{
    error::{Error, Result},
    paths::which,
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
};

const MAX_BYTES: usize = 64 * 1024 * 1024;

enum Backend {
    Wayland,
    X11,
}

fn backend() -> Result<Backend> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() && which("wl-copy").is_some() && which("wl-paste").is_some() {
        return Ok(Backend::Wayland);
    }
    if std::env::var_os("DISPLAY").is_some() && which("xclip").is_some() {
        return Ok(Backend::X11);
    }
    Err(Error::unavailable("No clipboard tool found. Install wl-clipboard (Wayland) or xclip (X11)."))
}

fn supported(mime: &str) -> bool {
    matches!(mime, "text/plain" | "text/html" | "image/png")
}

fn read_bytes(mut command: Command) -> Result<Vec<u8>> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut bytes = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        stdout.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    }
    let _ = child.wait();
    if bytes.len() > MAX_BYTES {
        return Err(Error::failed("Clipboard content is too large"));
    }
    Ok(bytes)
}

/// Types the clipboard currently offers, restricted to the ones this bridge handles.
fn available_types(backend: &Backend) -> Vec<String> {
    let listing = match backend {
        Backend::Wayland => {
            let mut command = Command::new("wl-paste");
            command.arg("--list-types");
            read_bytes(command)
        }
        Backend::X11 => {
            let mut command = Command::new("xclip");
            command.args(["-selection", "clipboard", "-o", "-t", "TARGETS"]);
            read_bytes(command)
        }
    };
    let listing = listing.unwrap_or_default();
    String::from_utf8_lossy(&listing)
        .lines()
        .map(|line| line.trim().split(';').next().unwrap_or("").to_owned())
        .filter(|mime| supported(mime))
        .collect()
}

fn read_type(backend: &Backend, mime: &str) -> Result<Vec<u8>> {
    let mut command;
    match backend {
        Backend::Wayland => {
            command = Command::new("wl-paste");
            command.args(["--no-newline", "--type", mime]);
        }
        Backend::X11 => {
            command = Command::new("xclip");
            command.args(["-selection", "clipboard", "-o", "-t", mime]);
        }
    }
    read_bytes(command)
}

/// Returns `{ items: [{ type, base64 }] }` for the types present on the clipboard.
pub fn read() -> Result<Value> {
    let backend = backend()?;
    let mut items = Vec::new();
    for mime in available_types(&backend) {
        // `text/plain;charset=utf-8` style entries were cut at ';' above.
        if let Ok(bytes) = read_type(&backend, &mime)
            && !bytes.is_empty()
        {
            items.push(json!({ "type": mime, "base64": B64.encode(bytes) }));
        }
    }
    Ok(json!({ "items": items }))
}

/// `args`: items [{ type, base64 }].
pub fn write(args: &Value) -> Result<Value> {
    let backend = backend()?;
    let items = args.get("items").and_then(Value::as_array).ok_or_else(|| Error::invalid("clipboard.write needs items"))?;
    let mut chosen: Option<(String, Vec<u8>)> = None;
    for mime in ["text/plain", "text/html", "image/png"] {
        if let Some(item) = items.iter().find(|item| item.get("type").and_then(Value::as_str) == Some(mime)) {
            let bytes = B64
                .decode(item.get("base64").and_then(Value::as_str).unwrap_or(""))
                .map_err(|error| Error::invalid(error.to_string()))?;
            if bytes.len() > MAX_BYTES {
                return Err(Error::failed("Clipboard content is too large"));
            }
            chosen = Some((mime.to_owned(), bytes));
            break;
        }
    }
    let (mime, bytes) = chosen.ok_or_else(|| Error::invalid("Only text/plain, text/html and image/png can be written"))?;
    let mut command;
    match backend {
        Backend::Wayland => {
            command = Command::new("wl-copy");
            command.args(["--type", mime.as_str()]);
        }
        Backend::X11 => {
            command = Command::new("xclip");
            command.args(["-selection", "clipboard", "-t", mime.as_str()]);
        }
    }
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&bytes)?;
    }
    // Both tools fork a background owner that keeps serving the selection.
    let status = child.wait()?;
    if !status.success() {
        return Err(Error::failed("The clipboard tool failed"));
    }
    Ok(Value::Null)
}
