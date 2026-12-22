//! What Aries cannot do for an extension, shown on its review and card.
//! Each entry applies when the manifest asks for the permission or declares
//! the manifest key. Keep this list true: remove an entry when the feature
//! is implemented.

use serde_json::Value;

use crate::manifest::Manifest;

enum Uses {
    /// An API permission; a trailing `.` matches the whole family.
    Permission(&'static str),
    /// A dotted path into the manifest.
    Key(&'static str),
}
use Uses::{Key, Permission};

const GAPS: &[(&[Uses], &str)] = &[
    (
        &[Permission("debugger")],
        "chrome.debugger is not available.",
    ),
    (
        &[Permission("nativeMessaging")],
        "Native messaging is not available.",
    ),
    (
        &[Permission("webRequestBlocking"), Permission("webRequest")],
        "Blocking or changing requests with webRequest is not available; declarativeNetRequest rules are applied where they map onto the Aries content blocker.",
    ),
    (
        &[Permission("proxy")],
        "chrome.proxy settings are ignored.",
    ),
    (
        &[Permission("identity"), Permission("identity.")],
        "Sign-in with chrome.identity is not available.",
    ),
    (
        &[Permission("offscreen")],
        "Offscreen documents are not available.",
    ),
    (
        &[Permission("sidePanel"), Key("side_panel")],
        "The side panel is not available.",
    ),
    (
        &[Permission("contextMenus"), Permission("menus")],
        "Context menu entries are not added yet.",
    ),
    (
        &[Key("devtools_page")],
        "DevTools panels from extensions are not available.",
    ),
    (
        &[Key("chrome_url_overrides")],
        "Replacing the new tab, history or bookmarks page is not supported.",
    ),
    (
        &[Key("commands")],
        "Extension keyboard shortcuts are not available.",
    ),
];

/// The limitations that apply to `manifest`. `permissions` are the API
/// permissions it asks for up front.
pub fn limitations(manifest: &Manifest, permissions: &[String]) -> Vec<String> {
    let mut out: Vec<String> = GAPS
        .iter()
        .filter(|(uses, _)| {
            uses.iter().any(|used| match used {
                Permission(name) => permissions.iter().any(|permission| {
                    permission == name || (name.ends_with('.') && permission.starts_with(name))
                }),
                Key(path) => declares(manifest.raw(), path),
            })
        })
        .map(|(_, text)| (*text).to_owned())
        .collect();
    // Content scripts run after the page has loaded and share the page's
    // JavaScript world until the engine gains isolated worlds.
    if !manifest.content_scripts().is_empty() {
        out.push(
            "Content scripts run after the page loads, in a wrapper function instead of a separate JavaScript world."
                .to_owned(),
        );
    }
    out
}

fn declares(raw: &Value, path: &str) -> bool {
    let mut value = raw;
    for part in path.split('.') {
        match value.get(part) {
            Some(next) => value = next,
            None => return false,
        }
    }
    !value.is_null()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_only_applicable_gaps() {
        let manifest = Manifest::from_value(json!({
            "manifest_version": 3,
            "permissions": ["storage", "debugger"],
            "devtools_page": "d.html"
        }));
        let out = limitations(&manifest, &manifest.permissions());
        assert_eq!(out.len(), 2);
    }
}
