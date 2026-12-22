//! The site information panel (lock button), per-site zoom, and clearing of
//! browsing data (cookies, site data, history, cache, download list).
//!
//! The panel shows the connection state, the ad blocker switch with the
//! number of blocked requests, each permission with Ask / Allow / Block, and
//! buttons for the site's cookies and site data. [`panel`] draws it; the
//! window passes a handler that carries out each [`SiteAction`].
//!
//! Cookies and the HTTP cache live inside the engine's profile, which this
//! file cannot reach. The app registers a [`SiteDataBackend`] (see the
//! report for the exact hook); until then clearing those two reports
//! `unavailable` instead of pretending.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use gpui::{Context, FontWeight, Window, div, prelude::*, px};
use serde_json::{Value, json};

use super::permission_prompt::{self, Decision, PermissionKind};
use crate::{
    icons::{Icon, glyph},
    palette::{Palette, text},
    ui::{chip, heading, menu_panel, pop_in, separator},
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Site data backend (cookies and cache)
// ---------------------------------------------------------------------------

/// One site the profile holds data for.
#[derive(Clone, Debug)]
pub struct SiteData {
    /// Registrable site, such as `example.com`.
    pub site: String,
    pub cookies: bool,
    pub storage: bool,
}

/// What the engine's profile must offer for the cookie manager and for
/// "Clear browsing data". Implemented by the app next to the engine.
pub trait SiteDataBackend: Send + Sync {
    /// Sites with cookies or stored data.
    fn sites(&self) -> Result<Vec<SiteData>, String>;
    /// Deletes cookies and site storage of these sites (and their subdomains).
    fn forget_sites(&self, sites: &[String]) -> Result<(), String>;
    /// Deletes all cookies and site storage changed in the last `seconds`
    /// (`None` is everything).
    fn clear_cookies(&self, seconds: Option<u64>) -> Result<(), String>;
    /// Empties the HTTP cache.
    fn clear_cache(&self) -> Result<(), String>;
}

static BACKEND: OnceLock<Arc<dyn SiteDataBackend>> = OnceLock::new();

pub fn set_backend(backend: Arc<dyn SiteDataBackend>) {
    let _ = BACKEND.set(backend);
}

fn backend() -> Result<&'static Arc<dyn SiteDataBackend>, &'static str> {
    BACKEND.get().ok_or("unavailable")
}

/// The cookie manager's backend. Cookies: the browser process's cookie hub
/// (pages in renderer processes, every tab shares it and a change reaches
/// the open tabs at once) and the page engine of this process (pages that run
/// here: process-per-site off, or after the renderer fallback). Both are
/// asked, so the manager always has an answer. Site storage (localStorage,
/// sessionStorage, IndexedDB, Cache Storage, storage buckets, service
/// workers): the engine of this process (the profile's saved storage) and
/// every live renderer process (they keep storage in memory).
pub struct EngineBackend;

const ENGINE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Origins with site storage, from this process's engine and the renderers.
fn storage_origins() -> Vec<String> {
    let mut origins = crate::host::with_engine_blocking(ENGINE_WAIT, |browser| {
        browser.site_storage_origins().unwrap_or_default()
    })
    .unwrap_or_default();
    origins.extend(crate::host::renderer_site_storage(None));
    origins.sort();
    origins.dedup();
    origins
}

impl SiteDataBackend for EngineBackend {
    fn sites(&self) -> Result<Vec<SiteData>, String> {
        let mut cookies: Vec<(String, usize)> = aries_core::cookie_hub::sites();
        if let Some(Ok(found)) =
            crate::host::with_engine_blocking(ENGINE_WAIT, |browser| browser.sites_with_cookies().map_err(|e| e.to_string()))
        {
            cookies.extend(found);
        }
        let mut by_site: std::collections::BTreeMap<String, SiteData> = std::collections::BTreeMap::new();
        for (site, count) in cookies {
            let entry = by_site.entry(site.clone()).or_insert(SiteData { site, cookies: false, storage: false });
            entry.cookies |= count > 0;
        }
        for origin in storage_origins() {
            let Some(site) = site_name(&origin) else { continue };
            by_site
                .entry(site.clone())
                .or_insert(SiteData { site, cookies: false, storage: false })
                .storage = true;
        }
        Ok(by_site.into_values().collect())
    }

    fn forget_sites(&self, sites: &[String]) -> Result<(), String> {
        aries_core::cookie_hub::clear_cookies_for_sites(sites);
        let wanted = sites.to_vec();
        let _ = crate::host::with_engine_blocking(ENGINE_WAIT, move |browser| browser.clear_cookies_for_sites(&wanted));
        // Every origin of these sites (and their subdomains).
        let origins: Vec<String> = storage_origins()
            .into_iter()
            .filter(|origin| {
                site_name(origin).is_some_and(|site| {
                    sites.iter().any(|wanted| site == *wanted || site.ends_with(&format!(".{wanted}")))
                })
            })
            .collect();
        if origins.is_empty() {
            return Ok(());
        }
        let engine_origins = origins.clone();
        let engine = crate::host::with_engine_blocking(ENGINE_WAIT, move |browser| {
            browser.clear_site_storage(&engine_origins).map_err(|error| format!("{error:#}"))
        });
        crate::host::renderer_site_storage(Some(&origins));
        match engine {
            Some(Err(error)) => Err(error),
            _ => Ok(()),
        }
    }

    fn clear_cookies(&self, seconds: Option<u64>) -> Result<(), String> {
        aries_core::cookie_hub::clear_recent_cookies(seconds);
        let _ = crate::host::with_engine_blocking(ENGINE_WAIT, move |browser| browser.clear_recent_cookies(seconds));
        Ok(())
    }

    fn clear_cache(&self) -> Result<(), String> {
        if aries_core::cookie_hub::is_open() {
            aries_core::cookie_hub::clear_http_cache().map_err(|error| format!("{error:#}"))?;
        }
        match crate::host::with_engine_blocking(ENGINE_WAIT, |browser| {
            browser.clear_http_cache().map_err(|error| format!("{error:#}"))
        }) {
            Some(Err(error)) => Err(error),
            _ => Ok(()),
        }
    }
}

/// `site` of a page address, as the cookie manager names it: the host
/// without `www.`.
pub fn site_name(url: &str) -> Option<String> {
    crate::content_blocking::site_of(url)
}

/// Answers `browsing_data_call`. Returns the page UI's `BrowsingDataResponse` shape.
pub fn browsing_data(call: &Value) -> Result<Value, String> {
    let error = |name: &str| Ok(json!({ "kind": "error", "error": name }));
    match call.get("kind").and_then(Value::as_str) {
        Some("sites") => match backend().and_then(|b| b.sites().map_err(|_| "failed")) {
            Ok(sites) => Ok(json!({
                "kind": "sites",
                "sites": sites.iter().map(|s| json!({
                    "site": s.site, "cookies": s.cookies, "storage": s.storage,
                })).collect::<Vec<_>>(),
                "partial": false,
            })),
            Err(name) => error(name),
        },
        Some("forget_site") => {
            let site = call.get("site").and_then(Value::as_str).unwrap_or("");
            if site.is_empty() || site.len() > 255 {
                return error("invalid");
            }
            forget(&[site.to_owned()])
        }
        Some("forget_page") => {
            let origin = call.get("origin").and_then(Value::as_str).unwrap_or("");
            match site_name(origin) {
                Some(site) => forget(&[site]),
                None => error("invalid"),
            }
        }
        Some("clear") => clear(call),
        _ => error("invalid"),
    }
}

fn forget(sites: &[String]) -> Result<Value, String> {
    match backend().map(|b| b.forget_sites(sites)) {
        Ok(Ok(())) => Ok(json!({ "kind": "cleared" })),
        Ok(Err(_)) => Ok(json!({ "kind": "error", "error": "failed" })),
        Err(name) => Ok(json!({ "kind": "error", "error": name })),
    }
}

fn clear(call: &Value) -> Result<Value, String> {
    let flag = |key: &str| call.get(key).and_then(Value::as_bool).unwrap_or(false);
    let seconds: Option<u64> = match call.get("range").and_then(Value::as_str) {
        Some("hour") => Some(3600),
        Some("day") => Some(86_400),
        Some("week") => Some(7 * 86_400),
        Some("four_weeks") => Some(28 * 86_400),
        Some("everything") => None,
        _ => return Ok(json!({ "kind": "error", "error": "invalid" })),
    };
    let mut complete = true;
    if flag("history") {
        let since = seconds.map(|s| aries_now().saturating_sub(s as i64));
        complete &= crate::page_commands::library::store::clear_since(since).is_ok();
    }
    if flag("downloads") {
        if let Some(client) = crate::downloads::client() {
            client.send(crate::downloads::DownloadCommand::Clear);
        }
    }
    if flag("cookies") {
        match backend() {
            Ok(b) => complete &= b.clear_cookies(seconds).is_ok(),
            Err(name) => return Ok(json!({ "kind": "error", "error": name })),
        }
    }
    if flag("cache") {
        match backend() {
            Ok(b) => complete &= b.clear_cache().is_ok(),
            Err(name) => return Ok(json!({ "kind": "error", "error": name })),
        }
    }
    Ok(json!({ "kind": if complete { "cleared" } else { "partly_cleared" } }))
}

fn aries_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// ---------------------------------------------------------------------------
// Per-site zoom
// ---------------------------------------------------------------------------

static ZOOM: Mutex<Option<BTreeMap<String, u32>>> = Mutex::new(None);
/// Zoom levels (percent) outside this range are refused.
const ZOOM_RANGE: std::ops::RangeInclusive<u32> = 25..=500;
const MAX_ZOOM_SITES: usize = 2000;

fn zoom_path() -> PathBuf {
    crate::settings::config_dir().join("site-zoom.json")
}

fn with_zoom<R>(change: impl FnOnce(&mut BTreeMap<String, u32>) -> R) -> R {
    let mut guard = lock(&ZOOM);
    let map = guard.get_or_insert_with(|| {
        std::fs::read_to_string(zoom_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    });
    change(map)
}

fn save_zoom(map: &BTreeMap<String, u32>) {
    let path = zoom_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(map) {
        let _ = std::fs::write(path, bytes);
    }
}

/// Zoom factor (1.0 = 100 %) saved for the site of `url`, if any. The window
/// asks when a tab navigates.
pub fn zoom_for(url: &str) -> Option<f64> {
    let site = site_name(url)?;
    with_zoom(|map| map.get(&site).map(|percent| f64::from(*percent) / 100.))
}

/// Saves the zoom of the site of `url`; 100 % forgets it.
pub fn set_zoom_for(url: &str, zoom: f64) {
    let Some(site) = site_name(url) else {
        return;
    };
    let percent = (zoom * 100.).round() as u32;
    with_zoom(|map| {
        if percent == 100 || !ZOOM_RANGE.contains(&percent) {
            map.remove(&site);
        } else if map.len() < MAX_ZOOM_SITES || map.contains_key(&site) {
            map.insert(site, percent);
        }
        save_zoom(map);
    });
}

/// Answers `zoom_call`.
pub fn zoom_call(call: &Value) -> Result<Value, String> {
    match call.get("kind").and_then(Value::as_str) {
        Some("levels") => {}
        Some("forget") => {
            let site = call.get("site").and_then(Value::as_str).unwrap_or("");
            if site.is_empty() || site.len() > 255 {
                return Ok(json!({ "kind": "error", "error": "invalid" }));
            }
            with_zoom(|map| {
                map.remove(site);
                save_zoom(map);
            });
        }
        Some("forget_all") => with_zoom(|map| {
            map.clear();
            save_zoom(map);
        }),
        _ => return Ok(json!({ "kind": "error", "error": "invalid" })),
    }
    let levels = with_zoom(|map| {
        map.iter()
            .map(|(site, percent)| json!({ "site": site, "percent": percent }))
            .collect::<Vec<_>>()
    });
    Ok(json!({ "kind": "levels", "levels": levels }))
}

// ---------------------------------------------------------------------------
// The panel
// ---------------------------------------------------------------------------

/// What the panel shows about the page in front.
#[derive(Clone, Debug)]
pub struct SiteInfo {
    pub url: String,
    pub host: String,
    pub origin: Option<String>,
    pub secure: bool,
    pub blocked: u64,
    pub blocking_paused: bool,
    pub zoom_percent: u32,
    pub decisions: Vec<(PermissionKind, Option<Decision>)>,
}

impl SiteInfo {
    pub fn for_url(url: &str, zoom: f64) -> Self {
        let origin = permission_prompt::origin_of(url);
        let saved = origin
            .as_deref()
            .map(permission_prompt::decisions_of)
            .unwrap_or_default();
        let decisions = PermissionKind::PANEL_KINDS
            .iter()
            .map(|kind| {
                (*kind, saved.iter().find(|(k, _)| k == kind).map(|(_, decision)| *decision))
            })
            .collect();
        Self {
            url: url.to_owned(),
            host: site_name(url).unwrap_or_else(|| "Local page".to_owned()),
            origin,
            secure: url.starts_with("https:"),
            blocked: crate::content_blocking::blocked_on(url),
            blocking_paused: crate::content_blocking::is_paused_for(url),
            zoom_percent: (zoom * 100.).round() as u32,
            decisions,
        }
    }
}

/// What a click in the panel asks for.
#[derive(Clone, Debug)]
pub enum SiteAction {
    /// Set (or with `None` forget) one permission of the site.
    Permission(PermissionKind, Option<Decision>),
    /// Pause or resume ad blocking on this site.
    PauseBlocking(bool),
    /// Delete the site's cookies and stored data.
    ForgetSiteData,
    /// Forget every permission of the site.
    ResetPermissions,
    ResetZoom,
}

/// Carries out the parts of a [`SiteAction`] that need no window state.
/// Returns true when the page should reload to see the change.
pub fn apply(info: &SiteInfo, action: &SiteAction) -> bool {
    match action {
        SiteAction::Permission(kind, decision) => {
            if let Some(origin) = &info.origin {
                let _ = permission_prompt::set_decision(origin, *kind, *decision, None);
            }
            true
        }
        SiteAction::PauseBlocking(paused) => {
            crate::content_blocking::set_paused_for(&info.url, *paused);
            true
        }
        SiteAction::ForgetSiteData => {
            if let Some(site) = site_name(&info.url) {
                let _ = backend().map(|b| b.forget_sites(&[site]));
            }
            true
        }
        SiteAction::ResetPermissions => {
            if let Some(origin) = &info.origin {
                permission_prompt::reset_origin(origin);
            }
            true
        }
        SiteAction::ResetZoom => {
            set_zoom_for(&info.url, 1.);
            false
        }
    }
}

fn state_name(decision: Option<Decision>) -> &'static str {
    match decision {
        None => "Ask",
        Some(Decision::Allow) => "Allow",
        Some(Decision::Block) => "Block",
    }
}

/// The panel under the lock button. `on_action` gets each click; call
/// [`apply`] there, then reload the tab when it returns true and `cx.notify()`.
pub fn panel<T: 'static>(
    info: &SiteInfo,
    colors: Palette,
    cx: &mut Context<T>,
    on_close: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    on_action: impl Fn(&mut T, SiteAction, &mut Window, &mut Context<T>) + 'static,
) -> gpui::AnyElement {
    let on_action = Rc::new(on_action);
    let (symbol, secure) = if info.url.starts_with("https:") {
        (Icon::Lock, "Connection is secure")
    } else if info.url.starts_with("http:") {
        (Icon::LockOpen, "Connection is not secure")
    } else {
        (Icon::Info, "Browser page")
    };
    let has_site = info.origin.is_some();
    let act = |id: &'static str, label: String, selected: bool, action: SiteAction, cx: &mut Context<T>| {
        let on_action = Rc::clone(&on_action);
        chip(id, label, selected, colors).on_click(cx.listener(move |view, _, window, cx| {
            on_action(view, action.clone(), window, cx);
        }))
    };
    let mut rows = div().flex().flex_col().gap(px(4.));
    if has_site {
        for (index, (kind, decision)) in info.decisions.iter().enumerate() {
            let kind = *kind;
            let decision = *decision;
            // Ask -> Allow -> Block -> Ask on each click.
            let next = match decision {
                None => Some(Decision::Allow),
                Some(Decision::Allow) => Some(Decision::Block),
                Some(Decision::Block) => None,
            };
            let on_action = Rc::clone(&on_action);
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().text_size(px(text::BODY)).child(kind.label()))
                    .child(
                        chip(("site-permission", index), state_name(decision), decision.is_some(), colors)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                on_action(view, SiteAction::Permission(kind, next), window, cx);
                            })),
                    ),
            );
        }
    }
    let panel = menu_panel("site-panel", colors)
        .top(px(84.))
        .left(px(98.))
        .w(px(300.))
        .px(px(14.))
        .py(px(12.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .on_mouse_down_out(cx.listener(move |view, _, window, cx| on_close(view, window, cx)))
        .child(
            div()
                .text_size(px(text::BODY))
                .font_weight(FontWeight::SEMIBOLD)
                .truncate()
                .child(info.host.clone()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .text_size(px(text::LABEL))
                .text_color(colors.muted)
                .child(glyph(symbol, colors.muted))
                .child(secure),
        )
        .when(has_site, |panel| {
            panel
                .child(separator(colors))
                .child(heading("Ad and tracker blocking", colors))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(text::LABEL))
                                .text_color(colors.muted)
                                .child(format!("{} blocked on this site", info.blocked)),
                        )
                        .child(act(
                            "site-blocking",
                            if info.blocking_paused { "Off".to_owned() } else { "On".to_owned() },
                            !info.blocking_paused,
                            SiteAction::PauseBlocking(!info.blocking_paused),
                            cx,
                        )),
                )
                .child(separator(colors))
                .child(heading("Permissions", colors))
                .child(rows)
                .child(separator(colors))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(act("site-forget-data", "Clear cookies and site data".into(), false, SiteAction::ForgetSiteData, cx))
                        .child(act("site-reset", "Reset permissions".into(), false, SiteAction::ResetPermissions, cx))
                        .when(info.zoom_percent != 100, |row| {
                            row.child(act(
                                "site-zoom",
                                format!("Zoom {}% · reset", info.zoom_percent),
                                false,
                                SiteAction::ResetZoom,
                                cx,
                            ))
                        }),
                )
        });
    pop_in(panel, "site-panel-in").into_any_element()
}
