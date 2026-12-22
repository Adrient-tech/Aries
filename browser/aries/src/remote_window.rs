//! W20: cross-process window links (popups with `window.opener` whose pages
//! run in different renderer processes).
//!
//! Each renderer page has stand-in WindowProxy objects (`remote_window.js`)
//! that queue their calls; the renderer drains the queue and sends it here as
//! `RendererEvent::RemoteWindow`. This router lives on the browser host
//! thread. It checks every message (a tab may only use links it is an end
//! of, message origins must belong to the sender's process site), then hands
//! it to the other end's tab, which delivers it into its page.
//!
//! Message kinds (JSON): `open {link, url, name}` (opener → browser),
//! `post {link, data, targetOrigin, origin}`, `port {link, port, data}`,
//! `navigate {link, url}`, `close {link}`, `focus {link}`, `selfclose {link}`,
//! `sever {link}`, `local {link, name}`; delivered back: `post`, `port`,
//! `closed {link}`, `alias {link, as}`, `backend {link, mode}`,
//! `opener-remote {link}`.
//!
//! Every popup that keeps its opener has a link, also one that starts in its
//! opener's own process (a "local" link: the opener holds the popup's native
//! window object and the popup holds the native opener). When such a popup,
//! or its opener, moves to another renderer process (a cross-site navigation),
//! the link turns remote: `tab_left_process` tells the end that is staying
//! behind to swap its window object for a stand-in (`backend` for the opener's
//! page, `opener-remote` for the popup's page). Nothing is retargeted inside
//! V8; only the object behind the page's proxy changes.
//!
//! The reserved link text `self` in a message means "the link this tab is the
//! popup of" (a popup does not know its link id when it started next to its
//! opener).

use std::{cell::RefCell, collections::HashMap};

use serde_json::{Value, json};
use tokio::sync::mpsc;

/// The JavaScript installed at document start in every renderer process.
const SCRIPT: &str = include_str!("remote_window.js");

/// Name prefix of an unnamed same-process popup: the opener's page puts the
/// popup's link behind it, the renderer host reads it off the new popup, and
/// the popup's first script clears it. It never reaches page code.
pub const LOCAL_MARK: &str = "__aries_local_";

/// A script that clears the marker name of a popup (for a blank first page,
/// where the popup's own start script may not run).
pub fn clear_marker_script() -> String {
    format!("if (typeof window.name === 'string' && window.name.startsWith('{LOCAL_MARK}')) window.name = '';")
}

/// Most bytes of one message's JSON text, before it is forwarded.
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
/// Most links one tab may open.
const MAX_LINKS_PER_TAB: usize = 64;
/// Longest window name the router remembers.
const MAX_NAME_BYTES: usize = 128;
/// The link id text that means "my own popup link" (see the module comment).
const SELF_LINK: &str = "self";

/// The `--named-windows=` argument text for a renderer process: a JSON object
/// of window name to link.
pub fn encode_named_windows(pairs: &[(String, String)]) -> String {
    let map: serde_json::Map<String, Value> =
        pairs.iter().map(|(name, link)| (name.clone(), Value::String(link.clone()))).collect();
    Value::Object(map).to_string()
}

/// Reads the `--named-windows=` argument back; anything malformed is dropped.
pub fn decode_named_windows(text: &str) -> Vec<(String, String)> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    map.into_iter()
        .filter_map(|(name, link)| {
            let link = link.as_str()?.to_owned();
            (!name.is_empty() && name.len() <= MAX_NAME_BYTES && valid_link(&link)).then_some((name, link))
        })
        .take(MAX_LINKS_PER_TAB)
        .collect()
}

/// The document-start script for a renderer of `site`, with `opener_link` when
/// the process hosts a popup whose opener lives in another process.
///
/// `named_windows` are the (name, link) pairs of windows this page's tab
/// opened before, so `window.open('', name)` finds them again after the tab
/// moved to another process.
pub fn document_start_script(site: &str, opener_link: Option<&str>, named_windows: &[(String, String)]) -> String {
    let named: serde_json::Map<String, Value> = named_windows
        .iter()
        .filter(|(name, link)| !name.is_empty() && valid_link(link))
        .map(|(name, link)| (name.clone(), Value::String(link.clone())))
        .collect();
    let config = json!({
        "site": site,
        "openerLink": opener_link.unwrap_or(""),
        "namedWindows": named,
    });
    SCRIPT.replacen(
        "/*ARIES_REMOTE_CONFIG*/ { site: '', openerLink: '', namedWindows: {} }",
        &config.to_string(),
        1,
    )
}

/// A link id as the page made it: short base-36 text.
pub fn valid_link(link: &str) -> bool {
    !link.is_empty() && link.len() <= 32 && link.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// What the router asks a remote tab to do.
pub enum ToTab {
    /// Deliver this JSON message into the page.
    Deliver(String),
    Navigate(String),
    Focus,
    Close,
}

/// What the router asks the window to do.
pub enum ToWindow {
    /// Open `url` in a new tab whose page has a stand-in opener for `link`.
    OpenPopup { url: String, link: String },
}

struct Link {
    opener: u64,
    popup: Option<u64>,
    /// Messages for the popup before its tab attached.
    queued: Vec<String>,
    /// The window name the opener used (empty for an unnamed popup).
    name: String,
    /// Opener and popup are pages of one renderer process, so each holds the
    /// other's native window object. Turns false for good when either end
    /// moves to another process.
    local: bool,
    /// The popup set `window.opener = null` while the link was local: the
    /// opener keeps its reference, the popup gets no opener after a move.
    severed: bool,
}

struct Tab {
    sender: mpsc::UnboundedSender<ToTab>,
    /// Site key of the tab's current renderer process.
    site: Option<String>,
}

#[derive(Default)]
struct Router {
    links: HashMap<String, Link>,
    tabs: HashMap<u64, Tab>,
    /// (opener tab, window name) to the link of the local popup with that name.
    by_name: HashMap<(u64, String), String>,
    /// Name claims an opener's page made before its popup tab registered.
    pending_claims: HashMap<(u64, String), String>,
    /// (opener tab, id the page chose) to the router's own link id.
    aliases: HashMap<(u64, String), String>,
    next_host_link: u64,
}

thread_local! {
    static ROUTER: RefCell<Router> = RefCell::new(Router::default());
}

/// A remote tab starts: messages for it go to `sender`. `opener_link` is set
/// for a popup tab opened for that link.
pub fn register_tab(key: u64, sender: mpsc::UnboundedSender<ToTab>, opener_link: Option<&str>) {
    ROUTER.with(|router| {
        let mut router = router.borrow_mut();
        router.tabs.insert(key, Tab { sender: sender.clone(), site: None });
        if let Some(link) = opener_link
            && let Some(entry) = router.links.get_mut(link)
            && entry.popup.is_none()
        {
            entry.popup = Some(key);
            for message in entry.queued.drain(..) {
                let _ = sender.send(ToTab::Deliver(message));
            }
        }
    });
}

/// The tab moved to a renderer process for `site`.
pub fn set_tab_site(key: u64, site: Option<String>) {
    ROUTER.with(|router| {
        if let Some(tab) = router.borrow_mut().tabs.get_mut(&key) {
            tab.site = site;
        }
    });
}

/// The tab closed: its peers learn that their stand-in is now closed.
pub fn unregister_tab(key: u64) {
    ROUTER.with(|router| {
        let mut router = router.borrow_mut();
        router.tabs.remove(&key);
        let mut notify = Vec::new();
        router.links.retain(|link, entry| {
            let peer = if entry.opener == key {
                entry.popup
            } else if entry.popup == Some(key) {
                Some(entry.opener)
            } else {
                return true;
            };
            if let Some(peer) = peer {
                notify.push((peer, link.clone()));
            }
            false
        });
        let Router { links, by_name, pending_claims, aliases, .. } = &mut *router;
        by_name.retain(|(opener, _), link| *opener != key && links.contains_key(link.as_str()));
        pending_claims.retain(|(opener, _), _| *opener != key);
        aliases.retain(|(opener, _), link| *opener != key && links.contains_key(link.as_str()));
        for (peer, link) in notify {
            if let Some(tab) = router.tabs.get(&peer) {
                let _ = tab.sender.send(ToTab::Deliver(json!({ "t": "closed", "link": link }).to_string()));
            }
        }
    });
}

/// A popup tab that starts in its opener's own renderer process. `claim` is
/// the link id the opener's page chose (an unnamed popup), `name` the popup's
/// window name. Returns the link, or `None` when the opener has too many.
pub fn register_local_popup(opener: u64, popup: u64, claim: Option<&str>, name: &str) -> Option<String> {
    ROUTER.with(|router| {
        let mut router = router.borrow_mut();
        let owned = router.links.values().filter(|entry| entry.opener == opener).count();
        if owned >= MAX_LINKS_PER_TAB || !router.tabs.contains_key(&opener) {
            return None;
        }
        let name: String = if name.len() <= MAX_NAME_BYTES { name.to_owned() } else { String::new() };
        let taken = |router: &Router, link: &str| {
            router.links.contains_key(link) || router.aliases.keys().any(|(_, alias)| alias == link)
        };
        let mut link = claim.filter(|link| valid_link(link) && *link != SELF_LINK && !taken(&*router, link)).map(str::to_owned);
        if link.is_none() && !name.is_empty() {
            link = router
                .pending_claims
                .remove(&(opener, name.clone()))
                .filter(|link| !taken(&*router, link));
        }
        let link = link.unwrap_or_else(|| loop {
            router.next_host_link += 1;
            let candidate = format!("h{:x}", router.next_host_link);
            if !taken(&*router, &candidate) {
                break candidate;
            }
        });
        if !name.is_empty() {
            router.by_name.insert((opener, name.clone()), link.clone());
        }
        router.links.insert(
            link.clone(),
            Link { opener, popup: Some(popup), queued: Vec::new(), name, local: true, severed: false },
        );
        Some(link)
    })
}

/// The link of the popup `popup` while it still shares its opener's process,
/// and whether the popup cut the opener (`window.opener = null`).
pub fn local_link_of(popup: u64) -> Option<(String, bool)> {
    ROUTER.with(|router| {
        router
            .borrow()
            .links
            .iter()
            .find(|(_, entry)| entry.local && entry.popup == Some(popup))
            .map(|(link, entry)| (link.clone(), entry.severed))
    })
}

/// The (name, link) pairs of the windows `opener` opened, for the renderer
/// process the tab moves to.
pub fn named_windows(opener: u64) -> Vec<(String, String)> {
    ROUTER.with(|router| {
        let mut pairs: Vec<(String, String)> = router
            .borrow()
            .links
            .iter()
            .filter(|(_, entry)| entry.opener == opener && !entry.name.is_empty())
            .map(|(link, entry)| (entry.name.clone(), link.clone()))
            .collect();
        pairs.sort();
        pairs
    })
}

/// The tab `key` moved to another renderer process. Every local link it is an
/// end of turns remote, and the end that stays in the old process swaps its
/// window object for a stand-in. Safe to call when nothing changed.
pub fn tab_left_process(key: u64) {
    ROUTER.with(|router| {
        let mut router = router.borrow_mut();
        let mut notify: Vec<(u64, String)> = Vec::new();
        for (link, entry) in router.links.iter_mut() {
            if !entry.local {
                continue;
            }
            if entry.popup == Some(key) {
                entry.local = false;
                notify.push((entry.opener, json!({ "t": "backend", "link": link, "mode": "remote" }).to_string()));
            } else if entry.opener == key {
                entry.local = false;
                if let Some(popup) = entry.popup.filter(|_| !entry.severed) {
                    notify.push((popup, json!({ "t": "opener-remote", "link": link }).to_string()));
                }
            }
        }
        for (peer, text) in notify {
            if let Some(tab) = router.tabs.get(&peer) {
                let _ = tab.sender.send(ToTab::Deliver(text));
            }
        }
    });
}

/// Handles the messages one tab's page queued (a JSON array).
pub fn route(from: u64, json_text: &str, window: &dyn Fn(ToWindow)) {
    if json_text.len() > MAX_MESSAGE_BYTES {
        return;
    }
    let Ok(Value::Array(messages)) = serde_json::from_str::<Value>(json_text) else {
        return;
    };
    for message in messages {
        route_one(from, message, window);
    }
}

fn route_one(from: u64, mut message: Value, window: &dyn Fn(ToWindow)) {
    let Some(kind) = message.get("t").and_then(Value::as_str).map(str::to_owned) else { return };
    let kind = kind.as_str();
    let Some(link) = message.get("link").and_then(Value::as_str).filter(|link| valid_link(link)) else {
        return;
    };
    let link = link.to_owned();
    ROUTER.with(|router| {
        let mut router = router.borrow_mut();
        if kind == "local" {
            // The opener's page names a window it opened natively (same process).
            let Some(name) = message
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty() && name.len() <= MAX_NAME_BYTES)
                .map(str::to_owned)
            else {
                return;
            };
            if link == SELF_LINK
                || router.links.contains_key(&link)
                || router.aliases.contains_key(&(from, link.clone()))
            {
                return;
            }
            let canonical = router
                .by_name
                .get(&(from, name.clone()))
                .filter(|canonical| router.links.get(*canonical).is_some_and(|entry| entry.opener == from))
                .cloned();
            match canonical {
                Some(canonical) => {
                    if router.aliases.keys().filter(|(opener, _)| *opener == from).count() >= MAX_LINKS_PER_TAB {
                        return;
                    }
                    router.aliases.insert((from, link.clone()), canonical.clone());
                    if let Some(tab) = router.tabs.get(&from) {
                        let text = json!({ "t": "alias", "link": link, "as": canonical }).to_string();
                        let _ = tab.sender.send(ToTab::Deliver(text));
                    }
                }
                None => {
                    if router.pending_claims.keys().filter(|(opener, _)| *opener == from).count() < MAX_LINKS_PER_TAB {
                        router.pending_claims.insert((from, name), link);
                    }
                }
            }
            return;
        }
        let link = if link == SELF_LINK {
            // The sender's own popup link, if it is the popup of one.
            match router.links.iter().find(|(_, entry)| entry.popup == Some(from)).map(|(link, _)| link.clone()) {
                Some(link) => link,
                None => return,
            }
        } else {
            router.aliases.get(&(from, link.clone())).cloned().unwrap_or(link)
        };
        // Forward under the router's own id, which is the one the other end knows.
        message["link"] = Value::String(link.clone());
        if kind == "open" {
            let Some(url) = message.get("url").and_then(Value::as_str) else { return };
            let Ok(parsed) = url::Url::parse(url) else { return };
            if !matches!(parsed.scheme(), "http" | "https") || router.links.contains_key(&link) {
                return;
            }
            let owned = router.links.values().filter(|entry| entry.opener == from).count();
            if owned >= MAX_LINKS_PER_TAB {
                return;
            }
            let name = message
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| name.len() <= MAX_NAME_BYTES)
                .unwrap_or("")
                .to_owned();
            router.links.insert(
                link.clone(),
                Link { opener: from, popup: None, queued: Vec::new(), name, local: false, severed: false },
            );
            drop(router);
            window(ToWindow::OpenPopup { url: url.to_owned(), link });
            return;
        }
        let Some(entry) = router.links.get(&link) else { return };
        let severed = entry.severed;
        let (peer, from_opener) = if entry.opener == from {
            (entry.popup, true)
        } else if entry.popup == Some(from) {
            (Some(entry.opener), false)
        } else {
            // Not an end of this link: a forged or stale message.
            return;
        };
        // A popup that cut its opener cannot reach it through the link any more.
        if severed && !from_opener && matches!(kind, "post" | "port" | "navigate" | "focus") {
            return;
        }
        match kind {
            "post" | "port" => {
                if kind == "post" {
                    // The page claims its origin; it must belong to its process's site.
                    let origin = message.get("origin").and_then(Value::as_str).unwrap_or("");
                    let sender_site = router.tabs.get(&from).and_then(|tab| tab.site.clone());
                    let claimed = url::Url::parse(origin).ok().map(|url| aries_process::site::site_key(&url));
                    if sender_site.is_none() || claimed != sender_site {
                        return;
                    }
                }
                let text = message.to_string();
                match peer.and_then(|peer| router.tabs.get(&peer)) {
                    Some(tab) => {
                        let _ = tab.sender.send(ToTab::Deliver(text));
                    }
                    None if from_opener => {
                        if let Some(entry) = router.links.get_mut(&link)
                            && entry.queued.len() < 256
                        {
                            entry.queued.push(text);
                        }
                    }
                    None => {}
                }
            }
            "navigate" => {
                let Some(url) = message.get("url").and_then(Value::as_str) else { return };
                if let Some(tab) = peer.and_then(|peer| router.tabs.get(&peer)) {
                    let _ = tab.sender.send(ToTab::Navigate(url.to_owned()));
                }
            }
            "focus" => {
                if let Some(tab) = peer.and_then(|peer| router.tabs.get(&peer)) {
                    let _ = tab.sender.send(ToTab::Focus);
                }
            }
            // Only the opener may close the popup it opened (script-closable).
            "close" if from_opener => {
                if let Some(tab) = peer.and_then(|peer| router.tabs.get(&peer)) {
                    let _ = tab.sender.send(ToTab::Close);
                }
            }
            "selfclose" if !from_opener => {
                if let Some(tab) = router.tabs.get(&from) {
                    let _ = tab.sender.send(ToTab::Close);
                }
            }
            // The popup set `window.opener = null`. A local link only notes it
            // (the opener keeps its reference); a remote link ends.
            "sever" if !from_opener => {
                if let Some(entry) = router.links.get_mut(&link)
                    && entry.local
                {
                    entry.severed = true;
                    return;
                }
                router.links.remove(&link);
                router.by_name.retain(|_, other| *other != link);
                if let Some(tab) = router.tabs.get(&entry_opener(from_opener, peer, from)) {
                    let _ = tab.sender.send(ToTab::Deliver(json!({ "t": "closed", "link": link }).to_string()));
                }
            }
            _ => {}
        }
    });
}

fn entry_opener(from_opener: bool, peer: Option<u64>, from: u64) -> u64 {
    if from_opener { from } else { peer.unwrap_or(from) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_gets_its_config() {
        let script = document_start_script("https://a.test", Some("abc"), &[]);
        assert!(script.contains("\"openerLink\":\"abc\""));
        assert!(script.contains("\"namedWindows\":{}"));
        assert!(!script.contains("ARIES_REMOTE_CONFIG"));
    }

    #[test]
    fn script_gets_named_windows_and_drops_bad_ones() {
        let named = [("side".to_owned(), "k1".to_owned()), ("bad".to_owned(), "not a link!".to_owned())];
        let script = document_start_script("https://a.test", None, &named);
        assert!(script.contains("\"side\":\"k1\""));
        assert!(!script.contains("not a link"));
    }

    #[test]
    fn the_script_placeholder_matches_the_javascript_file() {
        // `replacen` silently does nothing when the two texts drift apart.
        assert!(SCRIPT.contains("/*ARIES_REMOTE_CONFIG*/ { site: '', openerLink: '', namedWindows: {} }"));
        assert!(SCRIPT.contains(&format!("const LOCAL_MARK = '{LOCAL_MARK}';")));
    }

    #[test]
    fn named_windows_survive_the_command_line() {
        let pairs = vec![("side".to_owned(), "k1".to_owned()), ("other".to_owned(), "k2".to_owned())];
        let mut decoded = decode_named_windows(&encode_named_windows(&pairs));
        decoded.sort();
        assert_eq!(decoded, vec![("other".to_owned(), "k2".to_owned()), ("side".to_owned(), "k1".to_owned())]);
        assert!(decode_named_windows("not json").is_empty());
        assert!(decode_named_windows(r#"{"x":"bad link"}"#).is_empty());
        assert!(decode_named_windows(&format!(r#"{{"{}":"k1"}}"#, "n".repeat(MAX_NAME_BYTES + 1))).is_empty());
    }

    #[test]
    fn the_marker_script_clears_only_the_marker() {
        let script = clear_marker_script();
        assert!(script.contains(LOCAL_MARK));
        assert!(script.contains("window.name = ''"));
    }

    fn deliveries(receiver: &mut mpsc::UnboundedReceiver<ToTab>) -> Vec<String> {
        let mut texts = Vec::new();
        while let Ok(message) = receiver.try_recv() {
            if let ToTab::Deliver(text) = message {
                texts.push(text);
            }
        }
        texts
    }

    fn local_pair(opener: u64, popup: u64, claim: Option<&str>, name: &str) -> (
        String,
        mpsc::UnboundedReceiver<ToTab>,
        mpsc::UnboundedReceiver<ToTab>,
    ) {
        let (opener_tx, opener_rx) = mpsc::unbounded_channel();
        let (popup_tx, popup_rx) = mpsc::unbounded_channel();
        register_tab(opener, opener_tx, None);
        set_tab_site(opener, Some("https://a.test".into()));
        let link = register_local_popup(opener, popup, claim, name).expect("a link");
        register_tab(popup, popup_tx, None);
        set_tab_site(popup, Some("https://a.test".into()));
        (link, opener_rx, popup_rx)
    }

    #[test]
    fn a_same_process_popup_gets_a_local_link() {
        let (link, _opener_rx, _popup_rx) = local_pair(10, 11, Some("m1"), "");
        assert_eq!(link, "m1");
        assert_eq!(local_link_of(11), Some(("m1".to_owned(), false)));
        // The opener is not a popup of that link.
        assert_eq!(local_link_of(10), None);
    }

    #[test]
    fn a_link_the_renderer_claims_must_be_fresh_and_well_formed() {
        let (first, _a, _b) = local_pair(20, 21, Some("dup"), "");
        assert_eq!(first, "dup");
        // A second popup claiming the same id, the reserved id or garbage gets the router's own id.
        for (popup, claim) in [(22, "dup"), (23, "self"), (24, "no good!")] {
            let link = register_local_popup(20, popup, Some(claim), "").expect("a link");
            assert_ne!(link, claim);
            assert!(valid_link(&link));
        }
        // Another opener cannot take over a link either.
        let (other_tx, _other_rx) = mpsc::unbounded_channel();
        register_tab(25, other_tx, None);
        let stolen = register_local_popup(25, 26, Some("dup"), "").expect("a link");
        assert_ne!(stolen, "dup");
        // An opener that is not registered gets none.
        assert!(register_local_popup(999, 27, None, "").is_none());
    }

    #[test]
    fn a_popup_leaving_the_process_swaps_the_openers_backend() {
        let (link, mut opener_rx, mut popup_rx) = local_pair(30, 31, Some("m2"), "");
        tab_left_process(31);
        let sent = deliveries(&mut opener_rx);
        assert_eq!(sent.len(), 1);
        let message: Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(message["t"], "backend");
        assert_eq!(message["link"], link.as_str());
        assert_eq!(message["mode"], "remote");
        // The popup itself is told nothing (its new process starts with the link).
        assert!(deliveries(&mut popup_rx).is_empty());
        assert_eq!(local_link_of(31), None);
        // Calling again changes nothing.
        tab_left_process(31);
        assert!(deliveries(&mut opener_rx).is_empty());
        // Messages now flow through the router, in both directions.
        route(30, &format!(r#"[{{"t":"post","link":"{link}","data":1,"targetOrigin":"*","origin":"https://a.test"}}]"#), &|_| {});
        assert_eq!(deliveries(&mut popup_rx).len(), 1);
        set_tab_site(31, Some("https://b.test".into()));
        route(31, &format!(r#"[{{"t":"post","link":"{link}","data":2,"targetOrigin":"*","origin":"https://b.test"}}]"#), &|_| {});
        assert_eq!(deliveries(&mut opener_rx).len(), 1);
        // The popup's origin must belong to its new process's site.
        route(31, &format!(r#"[{{"t":"post","link":"{link}","data":3,"targetOrigin":"*","origin":"https://a.test"}}]"#), &|_| {});
        assert!(deliveries(&mut opener_rx).is_empty());
    }

    #[test]
    fn an_opener_leaving_the_process_tells_its_popups() {
        let (link, mut opener_rx, mut popup_rx) = local_pair(40, 41, Some("m3"), "side");
        assert_eq!(named_windows(40), vec![("side".to_owned(), "m3".to_owned())]);
        tab_left_process(40);
        let sent = deliveries(&mut popup_rx);
        assert_eq!(sent.len(), 1);
        let message: Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(message["t"], "opener-remote");
        assert_eq!(message["link"], link.as_str());
        assert!(deliveries(&mut opener_rx).is_empty());
        // The opener's new page still finds the window by name.
        assert_eq!(named_windows(40), vec![("side".to_owned(), "m3".to_owned())]);
        // The popup can now message the opener across processes.
        set_tab_site(40, Some("https://c.test".into()));
        route(41, &format!(r#"[{{"t":"post","link":"{link}","data":1,"targetOrigin":"*","origin":"https://a.test"}}]"#), &|_| {});
        assert_eq!(deliveries(&mut opener_rx).len(), 1);
    }

    #[test]
    fn a_named_popup_is_claimed_by_name_in_either_order() {
        // The popup tab registers first: the page's claim becomes an alias.
        let (link, mut opener_rx, mut popup_rx) = local_pair(50, 51, None, "side");
        assert!(link.starts_with('h'));
        route(50, r#"[{"t":"local","link":"pagelink1","name":"side"}]"#, &|_| {});
        let sent = deliveries(&mut opener_rx);
        assert_eq!(sent.len(), 1);
        let message: Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!((message["t"].as_str(), message["link"].as_str(), message["as"].as_str()), (Some("alias"), Some("pagelink1"), Some(link.as_str())));
        // The page's own id now works for its messages.
        route(50, r#"[{"t":"focus","link":"pagelink1"}]"#, &|_| {});
        assert!(matches!(popup_rx.try_recv(), Ok(ToTab::Focus)));
        // The claim comes first: the popup takes the page's id.
        let (opener_tx, _opener_rx) = mpsc::unbounded_channel();
        register_tab(52, opener_tx, None);
        route(52, r#"[{"t":"local","link":"pagelink2","name":"other"}]"#, &|_| {});
        let claimed = register_local_popup(52, 53, None, "other").expect("a link");
        assert_eq!(claimed, "pagelink2");
        assert_eq!(named_windows(52), vec![("other".to_owned(), "pagelink2".to_owned())]);
        // Someone else's claim for the same name does not bind.
        let (stranger_tx, _stranger_rx) = mpsc::unbounded_channel();
        register_tab(54, stranger_tx, None);
        route(54, r#"[{"t":"local","link":"pagelink3","name":"other"}]"#, &|_| {});
        assert_eq!(named_windows(54), Vec::new());
    }

    #[test]
    fn a_popup_cutting_its_opener_keeps_the_openers_reference() {
        let (link, mut opener_rx, mut popup_rx) = local_pair(60, 61, Some("m4"), "");
        route(61, r#"[{"t":"sever","link":"self"}]"#, &|_| {});
        // Still linked for the opener; no `closed`.
        assert!(deliveries(&mut opener_rx).is_empty());
        assert_eq!(local_link_of(61), Some((link.clone(), true)));
        // The opener's page swaps its backend when the popup later moves.
        tab_left_process(61);
        assert_eq!(deliveries(&mut opener_rx).len(), 1);
        // The popup is not linked back: its messages go nowhere.
        set_tab_site(61, Some("https://b.test".into()));
        route(61, &format!(r#"[{{"t":"post","link":"{link}","data":1,"targetOrigin":"*","origin":"https://b.test"}}]"#), &|_| {});
        // (Dropped by the router: the link is severed.)
        assert!(deliveries(&mut opener_rx).is_empty());
        assert!(deliveries(&mut popup_rx).is_empty());
    }

    #[test]
    fn a_popup_that_closes_ends_its_local_link() {
        let (link, mut opener_rx, _popup_rx) = local_pair(70, 71, Some("m5"), "side");
        unregister_tab(71);
        let sent = deliveries(&mut opener_rx);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("closed") && sent[0].contains(&link));
        assert_eq!(local_link_of(71), None);
        assert!(named_windows(70).is_empty());
        // The name is free again.
        let again = register_local_popup(70, 72, None, "side").expect("a link");
        assert_ne!(again, link);
    }

    #[test]
    fn a_tab_cannot_use_a_local_link_it_is_not_an_end_of() {
        let (link, mut opener_rx, mut popup_rx) = local_pair(80, 81, Some("m6"), "");
        let (stranger_tx, _stranger_rx) = mpsc::unbounded_channel();
        register_tab(82, stranger_tx, None);
        set_tab_site(82, Some("https://a.test".into()));
        route(82, &format!(r#"[{{"t":"navigate","link":"{link}","url":"https://x.test/"}},{{"t":"close","link":"{link}"}},{{"t":"sever","link":"{link}"}}]"#), &|_| {});
        route(82, r#"[{"t":"selfclose","link":"self"}]"#, &|_| {});
        assert!(popup_rx.try_recv().is_err());
        assert!(deliveries(&mut opener_rx).is_empty());
        assert_eq!(local_link_of(81), Some((link, false)));
    }

    #[test]
    fn an_opener_can_only_have_so_many_local_links() {
        let (opener_tx, _opener_rx) = mpsc::unbounded_channel();
        register_tab(90, opener_tx, None);
        for popup in 0..MAX_LINKS_PER_TAB as u64 {
            assert!(register_local_popup(90, 1000 + popup, None, "").is_some());
        }
        assert!(register_local_popup(90, 2000, None, "").is_none());
    }

    #[test]
    fn messages_only_flow_over_own_links() {
        let (opener_tx, mut opener_rx) = mpsc::unbounded_channel();
        let (popup_tx, mut popup_rx) = mpsc::unbounded_channel();
        let (other_tx, mut other_rx) = mpsc::unbounded_channel();
        register_tab(1, opener_tx, None);
        set_tab_site(1, Some("https://a.test".into()));
        let opened = std::cell::RefCell::new(Vec::new());
        route(1, r#"[{"t":"open","link":"k1","url":"https://b.test/"}]"#, &|event| {
            let ToWindow::OpenPopup { link, .. } = event;
            opened.borrow_mut().push(link);
        });
        assert_eq!(opened.borrow().as_slice(), ["k1".to_owned()]);
        // Sent before the popup attached: queued.
        route(1, r#"[{"t":"post","link":"k1","data":1,"targetOrigin":"*","origin":"https://a.test"}]"#, &|_| {});
        register_tab(2, popup_tx, Some("k1"));
        set_tab_site(2, Some("https://b.test".into()));
        assert!(matches!(popup_rx.try_recv(), Ok(ToTab::Deliver(_))));
        // A wrong origin claim is dropped.
        route(2, r#"[{"t":"post","link":"k1","data":1,"targetOrigin":"*","origin":"https://evil.test"}]"#, &|_| {});
        assert!(opener_rx.try_recv().is_err());
        route(2, r#"[{"t":"post","link":"k1","data":1,"targetOrigin":"*","origin":"https://b.test"}]"#, &|_| {});
        assert!(matches!(opener_rx.try_recv(), Ok(ToTab::Deliver(_))));
        // A third tab cannot use the link.
        register_tab(3, other_tx, None);
        route(3, r#"[{"t":"navigate","link":"k1","url":"https://x.test/"}]"#, &|_| {});
        assert!(popup_rx.try_recv().is_err());
        assert!(other_rx.try_recv().is_err());
        unregister_tab(2);
        assert!(matches!(opener_rx.try_recv(), Ok(ToTab::Deliver(text)) if text.contains("closed")));
    }
}
