//! Site permissions: the saved decisions, the prompt other code calls, and
//! the prompt bubble under the address field.
//!
//! # API for other tasks (media capture, geolocation, notifications, popups)
//!
//! ```ignore
//! use crate::browser::permission_prompt::{self, PermissionKind, PermissionRequest};
//! let answer = permission_prompt::request(PermissionRequest {
//!     tab: tab_id,
//!     origin: "https://meet.example".into(),
//!     kinds: vec![PermissionKind::Camera, PermissionKind::Microphone],
//! });
//! // `answer` is a tokio oneshot receiver: `answer.await` (or `blocking_recv`)
//! // gives `PermissionAnswer::Allow` or `Deny`. A saved decision answers at
//! // once without showing a bubble. Dropping the receiver cancels the ask.
//! ```
//!
//! Saved decisions also reach the engine as permission overrides:
//! [`engine_overrides`] builds the list for `Page::start_set_permission_overrides`.
//!
//! The shapes follow the upstream UI's `SitePermissionsView` and
//! `PagePermissionPromptView` (MPL-2.0).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use gpui::{Context, FontWeight, Window, div, prelude::*, px};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::{
    icons::{Icon, glyph},
    palette::{Palette, radius, text},
    ui::{chip, menu_panel, pop_in},
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Kinds and decisions
// ---------------------------------------------------------------------------

/// What a site can ask for. The first twelve are the upstream UI's own kinds (what
/// the Settings page lists); `Autoplay` and `Devices` (USB, HID, serial) are
/// Aries additions shown in the site panel only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionKind {
    Camera,
    Microphone,
    Geolocation,
    Notifications,
    ClipboardRead,
    Midi,
    Sensors,
    LocalFonts,
    AutomaticDownloads,
    Popups,
    Downloads,
    AppLinks,
    Autoplay,
    Devices,
}

impl PermissionKind {
    /// Kinds the Settings page lists, in display order.
    pub const PAGE_KINDS: [PermissionKind; 12] = [
        Self::Camera,
        Self::Microphone,
        Self::Geolocation,
        Self::Notifications,
        Self::ClipboardRead,
        Self::Midi,
        Self::Sensors,
        Self::LocalFonts,
        Self::AutomaticDownloads,
        Self::Popups,
        Self::Downloads,
        Self::AppLinks,
    ];

    /// Kinds the site panel offers, in display order.
    pub const PANEL_KINDS: [PermissionKind; 8] = [
        Self::Camera,
        Self::Microphone,
        Self::Geolocation,
        Self::Notifications,
        Self::Popups,
        Self::Autoplay,
        Self::Devices,
        Self::AutomaticDownloads,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Geolocation => "geolocation",
            Self::Notifications => "notifications",
            Self::ClipboardRead => "clipboard_read",
            Self::Midi => "midi",
            Self::Sensors => "sensors",
            Self::LocalFonts => "local_fonts",
            Self::AutomaticDownloads => "automatic_downloads",
            Self::Popups => "popups",
            Self::Downloads => "downloads",
            Self::AppLinks => "app_links",
            Self::Autoplay => "autoplay",
            Self::Devices => "devices",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::PAGE_KINDS
            .iter()
            .chain([Self::Autoplay, Self::Devices].iter())
            .copied()
            .find(|kind| kind.name() == name)
    }

    /// Words for the bubble and the site panel.
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Microphone => "Microphone",
            Self::Geolocation => "Location",
            Self::Notifications => "Notifications",
            Self::ClipboardRead => "Clipboard",
            Self::Midi => "MIDI devices",
            Self::Sensors => "Motion sensors",
            Self::LocalFonts => "Installed fonts",
            Self::AutomaticDownloads => "Automatic downloads",
            Self::Popups => "Pop-ups",
            Self::Downloads => "Downloads",
            Self::AppLinks => "Open apps",
            Self::Autoplay => "Sound and autoplay",
            Self::Devices => "USB, HID and serial devices",
        }
    }

    /// Names the engine knows this kind by (`PermissionOverrideRegistration`).
    fn engine_names(self) -> &'static [&'static str] {
        match self {
            Self::Camera => &["camera"],
            Self::Microphone => &["microphone"],
            Self::Geolocation => &["geolocation"],
            Self::Notifications => &["notifications"],
            Self::ClipboardRead => &["clipboard-read"],
            Self::Midi => &["midi"],
            Self::Sensors => &["accelerometer", "gyroscope", "magnetometer"],
            Self::LocalFonts => &["local-fonts"],
            _ => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Block,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    origin: String,
    kind: PermissionKind,
    decision: Decision,
    #[serde(default)]
    scheme: Option<String>,
}

// ---------------------------------------------------------------------------
// Saved decisions
// ---------------------------------------------------------------------------

static STORE: Mutex<Option<Vec<Entry>>> = Mutex::new(None);
/// Most saved decisions kept.
const MAX_ENTRIES: usize = 5000;
/// Bumped whenever a decision is saved; the window uses it to push new
/// overrides to the open tabs.
static SAVED_REVISION: AtomicU64 = AtomicU64::new(0);

fn store_path() -> PathBuf {
    crate::settings::config_dir().join("site-permissions.json")
}

fn with_store<R>(change: impl FnOnce(&mut Vec<Entry>) -> R) -> R {
    let mut guard = lock(&STORE);
    let entries = guard.get_or_insert_with(|| {
        std::fs::read_to_string(store_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    });
    change(entries)
}

fn save(entries: &[Entry]) {
    let path = store_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let temporary = path.with_extension("tmp");
    if let Ok(text) = serde_json::to_vec(entries)
        && std::fs::write(&temporary, text).is_ok()
    {
        let _ = std::fs::rename(&temporary, &path);
    }
}

/// `https://host[:port]` for an address; `None` for pages with no site.
pub fn origin_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    (origin != "null").then_some(origin)
}

/// The saved decision of `origin` for `kind`, if any.
pub fn saved_decision(origin: &str, kind: PermissionKind) -> Option<Decision> {
    with_store(|entries| {
        entries
            .iter()
            .find(|entry| entry.origin == origin && entry.kind == kind && entry.scheme.is_none())
            .map(|entry| entry.decision)
    })
}

/// Saves (or with `None` forgets) a decision. `scheme` is for `AppLinks`.
pub fn set_decision(
    origin: &str,
    kind: PermissionKind,
    decision: Option<Decision>,
    scheme: Option<&str>,
) -> Result<(), String> {
    if origin_of(origin).as_deref() != Some(origin) {
        return Err("origin must look like https://host".into());
    }
    with_store(|entries| {
        entries.retain(|entry| {
            !(entry.origin == origin && entry.kind == kind && entry.scheme.as_deref() == scheme)
        });
        if let Some(decision) = decision {
            if entries.len() >= MAX_ENTRIES {
                return Err("too many saved site decisions".to_owned());
            }
            entries.push(Entry {
                origin: origin.to_owned(),
                kind,
                decision,
                scheme: scheme.map(str::to_owned),
            });
        }
        save(entries);
        Ok(())
    })?;
    SAVED_REVISION.fetch_add(1, Ordering::Release);
    notify_window();
    Ok(())
}

/// Forgets every decision of one origin (site panel "Reset permissions").
pub fn reset_origin(origin: &str) {
    with_store(|entries| {
        entries.retain(|entry| entry.origin != origin);
        save(entries);
    });
    SAVED_REVISION.fetch_add(1, Ordering::Release);
    notify_window();
}

/// Changes whenever a decision is saved or forgotten.
pub fn saved_revision() -> u64 {
    SAVED_REVISION.load(Ordering::Acquire)
}

/// Decisions of `origin` (or all) as the upstream UI's `SitePermissionsView`.
pub fn site_permissions_view(origin: Option<&str>) -> Value {
    let entries: Vec<Value> = with_store(|entries| {
        entries
            .iter()
            .filter(|entry| origin.is_none_or(|origin| entry.origin == origin))
            .filter(|entry| PermissionKind::PAGE_KINDS.contains(&entry.kind))
            .map(|entry| {
                json!({
                    "origin": entry.origin,
                    "kind": entry.kind.name(),
                    "decision": match entry.decision {
                        Decision::Allow => "allow",
                        Decision::Block => "block",
                    },
                    "scheme": entry.scheme,
                })
            })
            .collect()
    });
    json!({
        "private": false,
        "complete": true,
        "kinds": PermissionKind::PAGE_KINDS.iter().map(|kind| kind.name()).collect::<Vec<_>>(),
        "entries": entries,
    })
}

/// Everything saved for `origin`, for the site panel.
pub fn decisions_of(origin: &str) -> Vec<(PermissionKind, Decision)> {
    with_store(|entries| {
        entries
            .iter()
            .filter(|entry| entry.origin == origin && entry.scheme.is_none())
            .map(|entry| (entry.kind, entry.decision))
            .collect()
    })
}

/// Saved decisions as engine permission overrides: `granted` or `denied`
/// for the origin. Kinds without a saved decision stay at the engine's
/// default (`prompt`). Push the list to a tab with
/// `Page::start_set_permission_overrides` after a navigation or when
/// [`saved_revision`] changes.
pub fn engine_overrides() -> Vec<aries_core::page::PermissionOverrideRegistration> {
    with_store(|entries| {
        entries
            .iter()
            .filter(|entry| entry.scheme.is_none())
            .flat_map(|entry| {
                let setting = match entry.decision {
                    Decision::Allow => "granted",
                    Decision::Block => "denied",
                };
                entry.kind.engine_names().iter().map(move |name| {
                    aries_core::page::PermissionOverrideRegistration {
                        permission: Value::String((*name).to_owned()),
                        setting: setting.to_owned(),
                        origin: Some(entry.origin.clone()),
                        embedded_origin: None,
                    }
                })
            })
            .collect()
    })
}

// ---------------------------------------------------------------------------
// The request API and the prompt queue
// ---------------------------------------------------------------------------

/// A site asks for one or more permissions.
#[derive(Clone, Debug)]
pub struct PermissionRequest {
    /// Tab the page lives in; the bubble shows while that tab is in front.
    pub tab: u64,
    /// `https://host[:port]` of the asking page.
    pub origin: String,
    /// Asked together (camera and microphone is one question).
    pub kinds: Vec<PermissionKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionAnswer {
    Allow,
    Deny,
}

/// What the person chose in the bubble (the upstream UI's decision names).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptDecision {
    AllowOnce,
    AlwaysAllow,
    DenyOnce,
    AlwaysDeny,
    Dismiss,
}

impl PromptDecision {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "allow_once" => Self::AllowOnce,
            "always_allow" => Self::AlwaysAllow,
            "deny_once" => Self::DenyOnce,
            "always_deny" => Self::AlwaysDeny,
            "dismiss" => Self::Dismiss,
            _ => return None,
        })
    }
}

struct Pending {
    item_id: String,
    request_id: String,
    request: PermissionRequest,
    reply: oneshot::Sender<PermissionAnswer>,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Pending>,
    /// The tab in front; its first pending request is the visible prompt.
    foreground: u64,
    next_id: u64,
}

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);
static CARD_HOST: AtomicBool = AtomicBool::new(false);
/// Most prompts waiting at once; further asks are denied.
const MAX_PENDING: usize = 16;

fn with_queue<R>(change: impl FnOnce(&mut Queue) -> R) -> R {
    let mut guard = lock(&QUEUE);
    change(guard.get_or_insert_with(Queue::default))
}

/// Asks for permissions. Answers at once when every kind has a saved
/// decision (any `Block` wins); otherwise a prompt is queued for the tab.
pub fn request(request: PermissionRequest) -> oneshot::Receiver<PermissionAnswer> {
    let (reply, answer) = oneshot::channel();
    let mut blocked = false;
    let mut all_allowed = !request.kinds.is_empty();
    for kind in &request.kinds {
        match saved_decision(&request.origin, *kind) {
            Some(Decision::Block) => blocked = true,
            Some(Decision::Allow) => {}
            None => all_allowed = false,
        }
    }
    if blocked || request.kinds.is_empty() {
        let _ = reply.send(PermissionAnswer::Deny);
        return answer;
    }
    if all_allowed {
        let _ = reply.send(PermissionAnswer::Allow);
        return answer;
    }
    let queued = with_queue(|queue| {
        queue.items.retain(|item| !item.reply.is_closed());
        if queue.items.len() >= MAX_PENDING {
            return Err(reply);
        }
        queue.next_id += 1;
        let id = queue.next_id;
        queue.items.push_back(Pending {
            item_id: format!("permission-{id}"),
            request_id: format!("request-{id}"),
            request,
            reply,
        });
        Ok(())
    });
    if let Err(reply) = queued {
        let _ = reply.send(PermissionAnswer::Deny);
    } else {
        announce();
    }
    answer
}

/// Tells the queue which tab is in front (call when the active tab changes).
pub fn set_foreground_tab(tab: u64) {
    let changed = with_queue(|queue| {
        let changed = queue.foreground != tab;
        queue.foreground = tab;
        changed
    });
    if changed {
        announce();
    }
}

/// A tab closed: its pending asks are denied.
pub fn tab_closed(tab: u64) {
    let dropped: Vec<Pending> = with_queue(|queue| {
        let (gone, kept): (VecDeque<_>, VecDeque<_>) =
            std::mem::take(&mut queue.items).into_iter().partition(|item| item.request.tab == tab);
        queue.items = kept;
        gone.into()
    });
    for item in dropped {
        let _ = item.reply.send(PermissionAnswer::Deny);
    }
    announce();
}

/// The prompt the window shows.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptView {
    pub item_id: String,
    pub request_id: String,
    pub origin: String,
    pub kinds: Vec<PermissionKind>,
}

/// The tab in front (the tab whose page most likely asked, for requests
/// that do not carry a tab, such as media capture).
pub fn foreground_tab() -> u64 {
    with_queue(|queue| queue.foreground)
}

/// Installs the media-capture permission handler: camera and microphone ask
/// through the prompt bubble (and saved decisions); screen sharing is asked by
/// the desktop portal's own picker, so it passes here.
pub fn install_capture_handler() {
    use aries_capture::PermissionKind as Capture;
    aries_capture::set_permission_handler(|origin, kinds| {
        let kinds: Vec<PermissionKind> = kinds
            .iter()
            .filter_map(|kind| match kind {
                Capture::Camera => Some(PermissionKind::Camera),
                Capture::Microphone => Some(PermissionKind::Microphone),
                Capture::Screen => None,
            })
            .collect();
        if kinds.is_empty() {
            return true;
        }
        // Runs on a capture worker thread, so blocking for the answer is fine.
        let answer = request(PermissionRequest { tab: foreground_tab(), origin: origin.to_owned(), kinds });
        matches!(answer.blocking_recv(), Ok(PermissionAnswer::Allow))
    });
}

/// The first pending prompt of the tab in front.
pub fn current_prompt() -> Option<PromptView> {
    with_queue(|queue| {
        queue
            .items
            .iter()
            .find(|item| item.request.tab == queue.foreground && !item.reply.is_closed())
            .map(|item| PromptView {
                item_id: item.item_id.clone(),
                request_id: item.request_id.clone(),
                origin: item.request.origin.clone(),
                kinds: item.request.kinds.clone(),
            })
    })
}

/// Answers a prompt. Returns false when it is gone (stale ids).
pub fn respond(item_id: &str, request_id: &str, decision: PromptDecision) -> bool {
    let pending = with_queue(|queue| {
        let index = queue
            .items
            .iter()
            .position(|item| item.item_id == item_id && item.request_id == request_id)?;
        queue.items.remove(index)
    });
    let Some(pending) = pending else {
        return false;
    };
    let answer = match decision {
        PromptDecision::AllowOnce | PromptDecision::AlwaysAllow => PermissionAnswer::Allow,
        PromptDecision::DenyOnce | PromptDecision::AlwaysDeny | PromptDecision::Dismiss => {
            PermissionAnswer::Deny
        }
    };
    let remember = match decision {
        PromptDecision::AlwaysAllow => Some(Decision::Allow),
        PromptDecision::AlwaysDeny => Some(Decision::Block),
        _ => None,
    };
    if let Some(remember) = remember {
        for kind in &pending.request.kinds {
            let _ = set_decision(&pending.request.origin, *kind, Some(remember), None);
        }
    }
    let _ = pending.reply.send(answer);
    announce();
    true
}

/// `page_permission_card_host`: the page chrome says whether it can show the
/// prompt as a card. Aries draws its own bubble, so this is only recorded.
pub fn set_card_host(available: bool) {
    CARD_HOST.store(available, Ordering::Relaxed);
}

/// the upstream UI's `PagePermissionPromptView` for the page-side chrome.
pub fn prompt_view_json() -> Value {
    let revision = with_queue(|queue| queue.next_id.to_string());
    let prompt = current_prompt().map(|prompt| {
        let kinds: Vec<&str> = prompt
            .kinds
            .iter()
            .filter(|kind| {
                matches!(
                    kind,
                    PermissionKind::Camera | PermissionKind::Microphone | PermissionKind::Geolocation
                )
            })
            .map(|kind| kind.name())
            .collect();
        json!({
            "profile_id": "default",
            "item_id": prompt.item_id,
            "request_id": prompt.request_id,
            "origin": prompt.origin,
            "kinds": kinds,
            "rememberable": true,
            "processing": false,
            "in_sidebar": CARD_HOST.load(Ordering::Relaxed),
            "blocked_by_system": false,
        })
    });
    json!({ "projection_revision": revision, "prompt": prompt })
}

static WINDOW_NOTIFIER: Mutex<Option<Box<dyn Fn() + Send + Sync>>> = Mutex::new(None);

/// The window registers a function that redraws it (for example it sends a
/// message the window's event loop turns into `cx.notify()`).
pub fn set_window_notifier(notifier: impl Fn() + Send + Sync + 'static) {
    *lock(&WINDOW_NOTIFIER) = Some(Box::new(notifier));
}

fn notify_window() {
    if let Some(notifier) = lock(&WINDOW_NOTIFIER).as_ref() {
        notifier();
    }
}

fn announce() {
    if let Some(pages) = crate::internal_pages::global() {
        pages.emit("aries:page-permission-prompt", prompt_view_json());
    }
    notify_window();
}

// ---------------------------------------------------------------------------
// The bubble
// ---------------------------------------------------------------------------

fn question(prompt: &PromptView) -> String {
    let host = prompt
        .origin
        .split_once("://")
        .map_or(prompt.origin.as_str(), |(_, rest)| rest);
    let things: Vec<&str> = prompt.kinds.iter().map(|kind| kind.label()).collect();
    let list = match things.as_slice() {
        [] => "something".to_owned(),
        [one] => one.to_lowercase(),
        [first, second] => format!("{} and {}", first.to_lowercase(), second.to_lowercase()),
        many => many.iter().map(|k| k.to_lowercase()).collect::<Vec<_>>().join(", "),
    };
    format!("{host} wants to use your {list}")
}

/// The prompt bubble, positioned under the address field. `on_answer` runs
/// with the person's choice; it should call [`respond`] with the prompt's
/// ids and redraw. Example in `BrowserWindow`:
///
/// ```ignore
/// permission_prompt::bubble(prompt, colors, cx, |_, prompt, decision, _, cx| {
///     permission_prompt::respond(&prompt.item_id, &prompt.request_id, decision);
///     cx.notify();
/// })
/// ```
pub fn bubble<T: 'static>(
    prompt: PromptView,
    colors: Palette,
    cx: &mut Context<T>,
    on_answer: impl Fn(&mut T, &PromptView, PromptDecision, &mut Window, &mut Context<T>) + 'static,
) -> gpui::AnyElement {
    let on_answer = Rc::new(on_answer);
    let button = |id: &'static str, label: &'static str, decision: PromptDecision, selected: bool, cx: &mut Context<T>| {
        let prompt = prompt.clone();
        let on_answer = Rc::clone(&on_answer);
        chip(id, label, selected, colors).on_click(cx.listener(move |view, _, window, cx| {
            on_answer(view, &prompt, decision, window, cx);
        }))
    };
    let panel = menu_panel("permission-bubble", colors)
        .top(px(84.))
        .left(px(98.))
        .w(px(320.))
        .px(px(14.))
        .py(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(glyph(Icon::Shield, colors.accent))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(text::BODY))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(question(&prompt)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.))
                .child(button("permission-allow-always", "Always allow", PromptDecision::AlwaysAllow, true, cx))
                .child(button("permission-allow-once", "Allow this time", PromptDecision::AllowOnce, false, cx))
                .child(button("permission-deny", "Don't allow", PromptDecision::DenyOnce, false, cx))
                .child(button("permission-deny-always", "Never allow", PromptDecision::AlwaysDeny, false, cx)),
        )
        .child(
            div()
                .text_size(px(text::CAPTION))
                .text_color(colors.faint)
                .rounded(px(radius::INSET))
                .child("Change this later in the site panel or Settings."),
        );
    pop_in(panel, "permission-bubble-in").into_any_element()
}
