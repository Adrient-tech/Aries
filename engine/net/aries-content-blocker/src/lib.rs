//! Ad and tracker blocking for every tab.
//!
//! The browser downloads EasyList-style filter lists and calls [`install`]
//! (or [`install_serialized`] with a cached engine). The network layer asks
//! [`should_block`] before each subresource request. Until a list is
//! installed, or while blocking is turned off, nothing is blocked.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::Engine;
use parking_lot::RwLock;

static ENABLED: AtomicBool = AtomicBool::new(true);
static ENGINE: RwLock<Option<Arc<Engine>>> = RwLock::new(None);
/// Sites (page hosts) where the user paused blocking.
static PAUSED_SITES: RwLock<Option<HashSet<String>>> = RwLock::new(None);
/// Requests blocked since start, and per page host (for the site panel).
static BLOCKED_TOTAL: AtomicU64 = AtomicU64::new(0);
static BLOCKED_BY_PAGE: parking_lot::Mutex<Option<HashMap<String, u64>>> =
    parking_lot::Mutex::new(None);
/// CSS selectors the user chose to hide on a site, by page host.
static PERSONAL_HIDES: RwLock<Option<HashMap<String, Vec<String>>>> = RwLock::new(None);
/// Most page hosts the per-page counter remembers.
const MAX_COUNTED_PAGES: usize = 512;

/// The kind of request, in the words filter lists use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestKind {
    Script,
    Stylesheet,
    Image,
    Font,
    Media,
    Fetch,
    Frame,
    Ping,
    Other,
}

impl RequestKind {
    fn as_filter_type(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Stylesheet => "stylesheet",
            Self::Image => "image",
            Self::Font => "font",
            Self::Media => "media",
            Self::Fetch => "xmlhttprequest",
            Self::Frame => "sub_frame",
            Self::Ping => "ping",
            Self::Other => "other",
        }
    }
}

/// Builds the engine from filter list texts and makes it live.
/// Returns how many lists were added.
pub fn install<'a>(lists: impl IntoIterator<Item = &'a str>) -> usize {
    let mut filters = FilterSet::new(false);
    let mut count = 0;
    for list in lists {
        filters.add_filter_list(list.to_owned(), ParseOptions::default());
        count += 1;
    }
    *ENGINE.write() = Some(Arc::new(Engine::new_with_filter_set(filters)));
    count
}

/// Loads an engine saved earlier with [`serialize`]. Faster than parsing.
pub fn install_serialized(bytes: &[u8]) -> bool {
    let mut engine = Engine::default();
    if engine.deserialize(bytes).is_err() {
        return false;
    }
    *ENGINE.write() = Some(Arc::new(engine));
    true
}

/// The live engine in a compact form for caching on disk.
pub fn serialize() -> Option<Vec<u8>> {
    ENGINE.read().as_ref().map(|engine| engine.serialize())
}

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn is_ready() -> bool {
    ENGINE.read().is_some()
}

/// Host part of an http(s) URL, lower case, without port or user info.
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Pauses or resumes blocking on one site (a host such as `news.example`).
/// A paused site also covers its subdomains.
pub fn set_site_paused(site: &str, paused: bool) {
    let site = site.trim().trim_start_matches("www.").to_ascii_lowercase();
    if site.is_empty() {
        return;
    }
    let mut guard = PAUSED_SITES.write();
    let set = guard.get_or_insert_with(HashSet::new);
    if paused {
        set.insert(site);
    } else {
        set.remove(&site);
    }
}

/// Replaces the whole paused list (used when settings load).
pub fn set_paused_sites(sites: impl IntoIterator<Item = String>) {
    *PAUSED_SITES.write() = Some(sites.into_iter().collect());
}

pub fn paused_sites() -> Vec<String> {
    let mut sites: Vec<String> = PAUSED_SITES
        .read()
        .as_ref()
        .map(|set| set.iter().cloned().collect())
        .unwrap_or_default();
    sites.sort();
    sites
}

/// True when blocking is paused for the page at `page_url`.
pub fn is_page_paused(page_url: &str) -> bool {
    let Some(host) = host_of(page_url) else {
        return false;
    };
    let guard = PAUSED_SITES.read();
    let Some(set) = guard.as_ref() else {
        return false;
    };
    let mut candidate = host.as_str();
    loop {
        if set.contains(candidate.trim_start_matches("www.")) {
            return true;
        }
        match candidate.split_once('.') {
            Some((_, rest)) if rest.contains('.') => candidate = rest,
            _ => return false,
        }
    }
}

/// Requests blocked since the browser started.
pub fn blocked_total() -> u64 {
    BLOCKED_TOTAL.load(Ordering::Relaxed)
}

/// Requests blocked on pages of `page_host` since the browser started.
pub fn blocked_on_page(page_host: &str) -> u64 {
    BLOCKED_BY_PAGE
        .lock()
        .as_ref()
        .and_then(|map| map.get(&page_host.to_ascii_lowercase()).copied())
        .unwrap_or(0)
}

fn record_block(page_url: &str) {
    BLOCKED_TOTAL.fetch_add(1, Ordering::Relaxed);
    let Some(host) = host_of(page_url) else {
        return;
    };
    let mut guard = BLOCKED_BY_PAGE.lock();
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() >= MAX_COUNTED_PAGES && !map.contains_key(&host) {
        map.clear();
    }
    *map.entry(host).or_insert(0) += 1;
}

/// True when the filter lists say this request is an ad or tracker.
/// `source_url` is the page (or frame) that makes the request.
pub fn should_block(url: &str, source_url: &str, kind: RequestKind) -> bool {
    if !is_enabled() || is_page_paused(source_url) {
        return false;
    }
    let Some(engine) = ENGINE.read().clone() else {
        return false;
    };
    let Ok(request) = Request::new(url, source_url, kind.as_filter_type(), "GET") else {
        return false;
    };
    let blocked = engine.check_network_request(&request).should_block();
    if blocked {
        record_block(source_url);
    }
    blocked
}

/// Replaces the selectors the user hides on `site` (a page host; subdomains
/// are covered too). An empty list removes the site.
pub fn set_personal_hides(site: &str, selectors: Vec<String>) {
    let site = site.trim().trim_start_matches("www.").to_ascii_lowercase();
    if site.is_empty() {
        return;
    }
    let mut guard = PERSONAL_HIDES.write();
    let map = guard.get_or_insert_with(HashMap::new);
    if selectors.is_empty() {
        map.remove(&site);
    } else {
        map.insert(site, selectors);
    }
}

fn personal_hides(page_url: &str) -> Vec<String> {
    let Some(host) = host_of(page_url) else {
        return Vec::new();
    };
    let guard = PERSONAL_HIDES.read();
    let Some(map) = guard.as_ref() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut candidate = host.as_str();
    loop {
        if let Some(list) = map.get(candidate.trim_start_matches("www.")) {
            found.extend(list.iter().cloned());
        }
        match candidate.split_once('.') {
            Some((_, rest)) if rest.contains('.') => candidate = rest,
            _ => return found,
        }
    }
}

/// CSS selectors to hide on this page (empty ad slots and banners, and the
/// elements the user hid by hand). Personal hides apply even before the
/// filter lists are loaded, but not while blocking is off or paused.
pub fn hidden_selectors(page_url: &str) -> Vec<String> {
    if !is_enabled() || is_page_paused(page_url) {
        return Vec::new();
    }
    let mut selectors = personal_hides(page_url);
    if let Some(engine) = ENGINE.read().clone() {
        selectors.extend(engine.url_cosmetic_resources(page_url).hide_selectors);
    }
    selectors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_listed_third_party_requests_only() {
        install([
            "||ads.example.net^\n@@||ads.example.net/allowed.js\nexample.org##.ad-banner",
        ]);
        let page = "https://news.example.org/story";
        assert!(should_block(
            "https://ads.example.net/banner.js",
            page,
            RequestKind::Script
        ));
        assert!(!should_block(
            "https://ads.example.net/allowed.js",
            page,
            RequestKind::Script
        ));
        assert!(!should_block(
            "https://cdn.example.org/app.js",
            page,
            RequestKind::Script
        ));
        assert!(hidden_selectors(page).contains(&".ad-banner".to_owned()));

        let saved = serialize().unwrap();
        assert!(install_serialized(&saved));
        assert!(should_block(
            "https://ads.example.net/banner.js",
            page,
            RequestKind::Script
        ));

        assert_eq!(blocked_on_page("news.example.org"), 2);
        set_site_paused("example.org", true);
        assert!(!should_block(
            "https://ads.example.net/banner.js",
            page,
            RequestKind::Script
        ));
        set_site_paused("example.org", false);

        set_enabled(false);
        assert!(!should_block(
            "https://ads.example.net/banner.js",
            page,
            RequestKind::Script
        ));
        set_enabled(true);
    }
}
