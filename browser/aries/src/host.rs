use std::{
    cell::RefCell,
    fs,
    future::pending,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use aries_core::{
    LayoutPolicy, OptionalResourceFetchMask, RendererDocumentLifecycleIdentity, RendererOutputItem,
    RendererOutputTransportMessage, RendererOwnerAction, RendererViewportEdit,
    RendererViewportEditor, RendererViewportNavigation, RendererViewportPointerInput,
    RendererViewportWheelInput,
    page::{
        BufferedViewportFrames, CompletedPageCommand, Page, PageInputExt, RendererAuxiliaryWindow,
        RendererDraggedFile, RendererPageWindowIdentity, RendererPopupActivationParts,
        ViewportBuffers, ViewportOutput, ViewportUpdate,
    },
    protocol_types::{DocumentActivity, ViewportSurface},
    runtime::{Browser, BrowserConfig},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::{JoinHandle, LocalSet},
};

use crate::downloads::{DownloadClient, Downloads};

#[path = "host_prerender.rs"]
mod prerender;

/// Where the events of each window go. Window 0 is the first one (the receiver
/// `BrowserHost::start` returns); `new_window` adds more, for tabs moved to a
/// window of their own. Events of a tab go to its window, events with no tab
/// (a popup of an in-process page) go to the window that is active.
#[derive(Default)]
struct WindowRoutes {
    senders: std::collections::HashMap<u64, mpsc::UnboundedSender<BrowserEvent>>,
    active: u64,
    next: u64,
}

/// A handle that delivers `BrowserEvent`s to the right window.
#[derive(Clone)]
struct EventSink {
    routes: Arc<std::sync::Mutex<WindowRoutes>>,
    window: Option<u64>,
}

impl EventSink {
    fn for_window(&self, window: Option<u64>) -> Self {
        Self { routes: self.routes.clone(), window }
    }

    fn send(&self, event: BrowserEvent) -> Result<(), ()> {
        let routes = self.routes.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = self.window.unwrap_or(routes.active);
        let sender = routes.senders.get(&id).or_else(|| routes.senders.get(&0));
        match sender {
            Some(sender) => sender.send(event).map_err(|_| ()),
            None => Err(()),
        }
    }
}

pub struct BrowserHost {
    routes: Arc<std::sync::Mutex<WindowRoutes>>,
    tabs: mpsc::UnboundedSender<OpenTab>,
    follow_display: bool,
    /// W20: new tabs run in their own renderer process (setting
    /// `process_per_site` or `ARIES_PROCESS_PER_SITE=1`; never with `ARIES_NO_PROCESSES=1`).
    remote: bool,
    profile: Option<PathBuf>,
    pub downloads: DownloadClient,
    worker: RefCell<Option<(oneshot::Sender<()>, thread::JoinHandle<()>)>>,
}

pub enum BrowserEvent {
    Popup(Box<RendererPopupActivationParts>),
    ClosePopup(RendererAuxiliaryWindow),
    /// W20: a renderer process asked for a new tab without an opener
    /// (`noopener` links): only the address is known.
    RemotePopup { url: String, background: bool },
    /// W20: a popup that stays in its opener's renderer process (with
    /// `window.opener`). Open it with `BrowserHost::open_remote_popup`.
    RemotePopupTab { popup: RemotePopup, background: bool },
    /// W20: the page of the remote tab with this key closed itself.
    CloseRemoteTab(u64),
    /// W20: the page of the remote tab with this key asked to come to the front.
    ActivateRemoteTab(u64),
    /// W20: a page opened a cross-site popup that keeps `window.opener`; open
    /// it with `BrowserHost::open_remote_opener_popup` (its own process).
    RemoteOpenerPopup { url: String, link: String },
    /// A page called `window.print()`: show the print dialog for its tab. A
    /// tab in a renderer process is named by `remote_key`; a tab in this
    /// process by the identity of the document that asked.
    PrintRequested {
        remote_key: Option<u64>,
        document: Option<RendererDocumentLifecycleIdentity>,
    },
    /// The Fullscreen API: a page asked the window to hide its chrome and fill
    /// the screen (`enter`), or to return to normal. Answer an `enter` with
    /// `TabCommand::Fullscreen(FullscreenAnswer::Done { .. })`. `remote_key`
    /// names a tab in a renderer process; `None` is a tab of this process.
    Fullscreen { remote_key: Option<u64>, request: u64, enter: bool },
}

/// The window's answers to the Fullscreen API.
#[derive(Clone, Copy, Debug)]
pub enum FullscreenAnswer {
    /// The window is fullscreen for the page (`ok`) or refused.
    Done { request: u64, ok: bool },
    /// The window left fullscreen (Esc, F11, tab switch, window manager).
    Exited,
}

/// Fullscreen requests of the pages in this process go to the window as
/// `BrowserEvent::Fullscreen`.
struct WindowFullscreenHost(EventSink);

impl aries_core::fullscreen_channel::FullscreenHost for WindowFullscreenHost {
    fn request(&self, request: aries_core::fullscreen_channel::FullscreenRequest) {
        use aries_core::fullscreen_channel::FullscreenRequest as Request;
        let event = match request {
            Request::Enter { request_id, .. } => {
                BrowserEvent::Fullscreen { remote_key: None, request: request_id, enter: true }
            }
            Request::Exit { .. } => BrowserEvent::Fullscreen { remote_key: None, request: 0, enter: false },
        };
        if self.0.send(event).is_err()
            && let Request::Enter { request_id, .. } = request
        {
            aries_core::fullscreen_channel::complete(request_id, Err("the window is gone".to_owned()));
        }
    }
}

/// Applies the window's fullscreen answer to the pages of this process.
fn apply_fullscreen_answer(answer: FullscreenAnswer) {
    match answer {
        FullscreenAnswer::Done { request, ok } => aries_core::fullscreen_channel::complete(
            request,
            if ok { Ok(()) } else { Err("the window could not enter fullscreen".to_owned()) },
        ),
        FullscreenAnswer::Exited => aries_core::fullscreen_channel::notify_exited(),
    }
}

pub struct TabConnection {
    pub commands: mpsc::UnboundedSender<TabCommand>,
    pub state: watch::Receiver<TabState>,
    pub viewport: Arc<ViewportOutput>,
    pub display_ticks: Option<watch::Sender<(u64, Instant)>>,
    pub window_identity: RendererPageWindowIdentity,
    /// W20: set for tabs whose page runs in a renderer process.
    pub remote_key: Option<u64>,
}

#[derive(Clone, Default)]
pub struct TabState {
    pub navigation: Option<RendererViewportNavigation>,
    pub document: Option<RendererDocumentLifecycleIdentity>,
    pub favicon: Option<Arc<gpui::RenderImage>>,
    pub pending_url: Option<String>,
    pub loading: bool,
    pub error: Option<String>,
    pub editor: Option<RendererViewportEditor>,
    pub editor_ack: Option<u64>,
    /// The page's process stopped answering for several seconds (a script
    /// that never ends). The window shows "Page unresponsive" with Wait
    /// (`TabCommand::WaitForPage`) and Close. Cleared when the page answers again.
    pub unresponsive: bool,
}

/// The text shown in `TabState::error` while a page is unresponsive.
const UNRESPONSIVE_MESSAGE: &str = "This page is not responding.";

/// Page facts the right-click menu needs.
#[derive(Clone, Debug, Default)]
pub struct ContextTarget {
    pub link: Option<String>,
    pub image: Option<String>,
    pub selection: Option<String>,
    pub editable: bool,
}

/// Script run at the clicked point. It only reads the page.
const CONTEXT_PROBE: &str = "((x,y)=>{const e=document.elementFromPoint(x,y);\
const s=String(globalThis.getSelection?getSelection():'').trim().slice(0,1000);\
if(!e)return{selection:s};\
const a=e.closest&&e.closest('a[href]');const i=e.closest&&e.closest('img');\
const ed=e.closest&&e.closest('input,textarea,[contenteditable],[contenteditable=true]');\
return{link:a?a.href:null,image:i?(i.currentSrc||i.src):null,selection:s,editable:!!ed};})";

impl ContextTarget {
    fn from_probe(value: &serde_json::Value) -> Self {
        // The protocol payload wraps the value as {"result": {"value": ...}}.
        let value = value
            .pointer("/result/value")
            .or_else(|| value.get("value"))
            .unwrap_or(value);
        let text = |key: &str| {
            value
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        Self {
            link: text("link"),
            image: text("image"),
            selection: text("selection"),
            editable: value.get("editable").and_then(|v| v.as_bool()).unwrap_or(false),
        }
    }
}

/// One touch contact event for the page.
pub struct TouchInput {
    pub document: RendererDocumentLifecycleIdentity,
    pub viewport_revision: u64,
    /// `touchstart`, `touchmove`, `touchend` or `touchcancel`.
    pub event: &'static str,
    /// `(Touch.identifier, x, y)`, the position in viewport CSS px.
    pub point: (i32, f64, f64),
}

pub enum TabCommand {
    Navigate(Option<String>),
    History(i64),
    Stop,
    Viewport {
        surface: ViewportSurface,
        revision: u64,
        pointer_position: Option<(f64, f64)>,
    },
    Activity(DocumentActivity),
    Pointer(RendererViewportPointerInput),
    PointerPosition {
        viewport_revision: u64,
        position: Option<(f64, f64)>,
    },
    CancelPointer {
        document: RendererDocumentLifecycleIdentity,
        viewport_revision: u64,
    },
    Wheel(RendererViewportWheelInput),
    Key(KeyInput),
    InsertText(String),
    Edit(RendererViewportEdit),
    Copy {
        document: RendererDocumentLifecycleIdentity,
        reply: oneshot::Sender<Option<String>>,
    },
    /// Fetches a resource the page shows (an image, or a link's target) with
    /// the page's own credentials and saves it into the download list.
    SaveResource {
        url: String,
        document: Option<String>,
    },
    /// Runs a script in the page and returns its JSON value (used by the AI
    /// panel to read the page and to carry out approved actions).
    Evaluate {
        script: String,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// What sits under a point of the page, for the right-click menu.
    Inspect {
        x: f64,
        y: f64,
        reply: oneshot::Sender<ContextTarget>,
    },
    DropFiles {
        document: RendererDocumentLifecycleIdentity,
        position: (f64, f64),
        paths: Vec<PathBuf>,
        modifiers: u8,
    },
    /// Prints the page with the settings of the print dialog: the PDF, the
    /// page count and page thumbnails (see `print.rs`). Tabs in a renderer
    /// process print there and the answer comes over the wire.
    Print {
        request: crate::print::PrintRequest,
        reply: oneshot::Sender<Result<crate::print::PrintOutput, String>>,
    },
    /// The window's color scheme reached the page without a reload:
    /// `Some(true)` dark, `Some(false)` light, `None` follow the system. The
    /// page's `prefers-color-scheme` media queries change and its scripts get
    /// `change` events. A new tab starts with the last value sent.
    ColorScheme(Option<bool>),
    /// Saved permission decisions as `(origin, permission, setting)` with
    /// setting `granted` or `denied` (`permission_prompt::engine_overrides`).
    PermissionOverrides(Vec<(String, String, String)>),
    /// Takes a screenshot of the page as PNG bytes (the MCP screenshot tool,
    /// "Save page as image"). `full_page` captures the whole document. Works
    /// for tabs in this process and for tabs in renderer processes.
    Capture {
        full_page: bool,
        reply: oneshot::Sender<Result<Vec<u8>, String>>,
    },
    /// The person chose to keep waiting for a page marked `unresponsive`:
    /// the hang timer starts again.
    WaitForPage,
    /// A wheel event the compositor already scrolled for: the page gets the
    /// DOM events only (see `surface.rs` and G2-compositor.md).
    CompositorWheel(RendererViewportWheelInput),
    /// A touch contact event for the page (see `touch_view.rs`): `touchstart`, `touchmove`,
    /// `touchend` or `touchcancel` with the pointer events that go with them. A tab in a
    /// renderer process gets the primary contact as mouse events instead (the renderer wire
    /// has no touch request).
    Touch(TouchInput),
    /// The compositor moved the root scroller to `offset`.
    CompositorScroll {
        document: RendererDocumentLifecycleIdentity,
        /// Layer key of the scroller (0 for the root).
        layer: u64,
        offset: (f64, f64),
    },
    /// Compositor animations started, iterated, finished or were canceled:
    /// the page runs its own animation model now, so its events fire promptly.
    CompositorAnimationEvents(Vec<aries_compositor::AnimationEvent>),
    /// DevTools: opens or closes a V8 inspector session of the page (see
    /// `host_inspector.rs`). Commands of an open session do not come through
    /// here: they must reach V8 while the page is paused at a breakpoint.
    Inspector(crate::host_inspector::InspectorCommand),
    /// DevTools device emulation (see `host_emulation.rs`): the whole state as
    /// JSON, `{}` for none. The reply says whether the page took it.
    Emulation { json: String, reply: oneshot::Sender<Result<(), String>> },
    /// DevTools: a `DOMDebugger` request the page answers itself (see `dom_debugger`).
    DomDebugger { json: String, reply: oneshot::Sender<Result<serde_json::Value, String>> },
    /// The window's answer to a `BrowserEvent::Fullscreen`.
    Fullscreen(FullscreenAnswer),
}

/// The last color scheme sent with `TabCommand::ColorScheme`: 0 system,
/// 1 light, 2 dark. New tabs and new renderer processes start with it.
static COLOR_SCHEME: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn scheme_code(scheme: Option<bool>) -> u8 {
    match scheme {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }
}

fn emulated_scheme(code: u8) -> aries_core::page::EmulatedMediaOverrides {
    aries_core::page::EmulatedMediaOverrides {
        color_scheme: match code {
            1 => Some("light".to_owned()),
            2 => Some("dark".to_owned()),
            _ => None,
        },
        ..Default::default()
    }
}

/// The permission decisions last sent with `TabCommand::PermissionOverrides`;
/// a renderer process that starts later gets them too.
static PERMISSION_OVERRIDES: std::sync::Mutex<Vec<(String, String, String)>> = std::sync::Mutex::new(Vec::new());

fn remember_permission_overrides(entries: &[(String, String, String)]) {
    if let Ok(mut known) = PERMISSION_OVERRIDES.lock() {
        *known = entries.to_vec();
    }
}

fn permission_registrations(
    entries: Vec<(String, String, String)>,
) -> Vec<aries_core::page::PermissionOverrideRegistration> {
    entries
        .into_iter()
        .map(|(origin, permission, setting)| aries_core::page::PermissionOverrideRegistration {
            permission: serde_json::Value::String(permission),
            setting,
            origin: Some(origin),
            embedded_origin: None,
        })
        .collect()
}

impl TabCommand {
    fn superseded_by(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Viewport { .. }, Self::Viewport { .. }) => true,
            (Self::Pointer(previous), Self::Pointer(next)) => {
                previous.event == "mousemove"
                    && next.event == "mousemove"
                    && previous.document == next.document
                    && previous.viewport_revision == next.viewport_revision
                    && previous.buttons == 0
                    && next.buttons == 0
                    && previous.modifiers == next.modifiers
            }
            _ => false,
        }
    }
}

pub struct KeyInput {
    pub event: &'static str,
    pub key: String,
    pub code: String,
    pub text: Option<String>,
    pub modifiers: u8,
    pub repeat: bool,
}

struct OpenTab {
    commands: mpsc::UnboundedReceiver<TabCommand>,
    state: watch::Sender<TabState>,
    viewport: Arc<ViewportOutput>,
    display_ticks: Option<watch::Receiver<(u64, Instant)>>,
    page: TabPage,
    remote_key: Option<u64>,
    /// The window whose receiver gets this tab's events (`None`: the active window).
    window: Option<u64>,
}

/// W20: numbers for remote tabs, unique in this browser process.
fn next_remote_key() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

enum TabPage {
    New(RendererPageWindowIdentity),
    Popup(Box<RendererPopupActivationParts>),
    /// W20: the page runs in a renderer process; the host only relays.
    Remote(Option<PathBuf>),
    /// W20: a popup that lives in its opener's renderer process.
    RemotePopup(Option<PathBuf>, RemotePopup),
    /// W20: a cross-site popup in its own process; its opener is in another
    /// process and is reached through the window link (address, link id).
    RemoteOpener(Option<PathBuf>, String, String),
}

impl BrowserHost {
    pub fn start(
        profile: Option<PathBuf>,
        max_fps: Option<u32>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<BrowserEvent>)> {
        let directory = dirs::download_dir()
            .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
            .unwrap_or_else(|| std::env::temp_dir().join("aries-downloads"));
        Self::start_with_download_directory(profile, directory, max_fps)
    }

    fn start_with_download_directory(
        profile: Option<PathBuf>,
        directory: PathBuf,
        max_fps: Option<u32>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<BrowserEvent>)> {
        let (sender, mut requests) = mpsc::unbounded_channel::<OpenTab>();
        let (first_events, event_rx) = mpsc::unbounded_channel();
        let routes = Arc::new(std::sync::Mutex::new(WindowRoutes {
            senders: std::collections::HashMap::from([(0, first_events)]),
            active: 0,
            next: 1,
        }));
        let events = EventSink { routes: routes.clone(), window: None };
        aries_core::fullscreen_channel::set_host(Arc::new(WindowFullscreenHost(events.clone())));
        let (client, mut download_commands, download_entries) =
            DownloadClient::channel(directory.clone());
        let (shutdown, mut stopping) = oneshot::channel();
        // Persistent EME licenses (Clear Key `persistent-license`) live with the
        // profile; a private profile keeps them in memory only.
        aries_eme::set_license_store_root(match profile.as_deref() {
            Some(dir) if crate::page_commands::shell::is_private_profile(dir) => None,
            Some(dir) => Some(dir.join("MediaLicenses")),
            None => Some(crate::settings::config_dir().join("MediaLicenses")),
        });
        // W20: renderer processes are on unless the setting, the flag or the kill switch turns them off.
        let remote = RemoteTab::wanted();
        if remote {
            clean_stale_staging();
            // One cookie jar for every tab: this process owns the profile's cookies and
            // relays every change to the renderers (`aries_core::cookie_hub`).
            let persistent = profile
                .as_deref()
                .filter(|dir| !crate::page_commands::shell::is_private_profile(dir));
            if let Err(error) = aries_core::cookie_hub::open(persistent) {
                eprintln!("aries: cookies are not saved to the profile: {error:#}");
                let _ = aries_core::cookie_hub::open(None);
            }
            aries_core::cookie_hub::set_broadcast(|bytes| relay_cookie_change(None, bytes));
        }
        let remote_profile = profile.clone();
        // `video.requestPictureInPicture()`: the in-page mini player (the
        // window's media strip follows it by its probe).
        aries_core::install_in_page_picture_in_picture_host();
        // Work for this process's page engine from other threads (site data manager).
        let (engine_jobs_sender, mut engine_jobs) = mpsc::unbounded_channel::<EngineJob>();
        let _ = ENGINE_JOBS.set(engine_jobs_sender);
        let worker = thread::Builder::new()
            .name("aries-host".into())
            .spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let runtime = match result {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        eprintln!("Could not start browser host: {error}");
                        return;
                    }
                };
                let tabs = LocalSet::new();
                tabs.block_on(&runtime, async move {
                    // The page engine of this process. With renderer processes it
                    // is built only when they cannot run (see `build_browser`).
                    let engine_profile = profile.clone();
                    let build_browser = move || -> Result<Browser, String> {
                        let mut resources =
                            OptionalResourceFetchMask::IMAGE | OptionalResourceFetchMask::FONT;
                        if cfg!(all(any(target_os = "linux", target_os = "macos"), target_pointer_width = "64")) {
                            // Audio, generic media and subtitle tracks were skipped
                            // before, so sound and captions never loaded.
                            resources |= OptionalResourceFetchMask::VIDEO
                                | OptionalResourceFetchMask::AUDIO
                                | OptionalResourceFetchMask::MEDIA
                                | OptionalResourceFetchMask::TEXT_TRACK;
                        }
                        let mut config = BrowserConfig::default()
                            .with_layout_policy(LayoutPolicy::Realtime)
                            .with_optional_resource_fetch_mask(resources);
                        if let Some(max_fps) = max_fps {
                            config.set_realtime_max_fps(max_fps);
                        }
                        // Renderer processes do not open the profile (the browser holds its
                        // lock and owns the cookies): their other storage is in memory.
                        let in_renderer = std::env::args().any(|argument| argument == "--aries-helper=renderer");
                        config.set_profile_dir(if in_renderer { None } else { engine_profile.clone() });
                        // W20: inside a renderer process, the cross-process window
                        // stand-ins (remote_window.js) run at every document start.
                        if let Some(script) = CHILD_REMOTE_SCRIPT.get() {
                            config.add_document_start_script(script.clone());
                        }
                        Browser::new(config).map_err(|error| error.to_string())
                    };
                    // W20: with one renderer process per site the browser runs no
                    // page engine of its own (no V8, no layout threads), which keeps
                    // its memory small.
                    let mut browser = if remote {
                        None
                    } else {
                        match build_browser() {
                            Ok(browser) => Some(browser),
                            Err(error) => {
                                loop {
                                    tokio::select! {
                                        _ = &mut stopping => break,
                                        tab = requests.recv() => {
                                            let Some(tab) = tab else { break };
                                            tab.state.send_modify(|state| state.error = Some(error.clone()));
                                        }
                                    }
                                }
                                return;
                            }
                        }
                    };
                    let mut renderer_output = browser.as_ref().map(Browser::subscribe_viewport_actions);
                    let downloads = Downloads::new(
                        browser.as_ref().map(Browser::resource_request_client),
                        download_entries,
                        directory,
                        profile.as_deref(),
                    );
                    loop {
                        tokio::select! {
                            _ = &mut stopping => break,
                            tab = requests.recv() => {
                                let Some(tab) = tab else { break };
                                if matches!(tab.page, TabPage::Remote(_) | TabPage::RemotePopup(..) | TabPage::RemoteOpener(..)) {
                                    let window = tab.window;
                                    tokio::task::spawn_local(run_remote_tab(Rc::clone(&downloads), events.for_window(window), tab));
                                    continue;
                                }
                                // Renderer processes could not start (or are off for this
                                // tab): the page runs in this process. The engine is built
                                // the first time it is needed.
                                if browser.is_none() {
                                    // The cookie hub holds the profile; the engine in this process opens it itself.
                                    aries_core::cookie_hub::close();
                                    match build_browser() {
                                        Ok(built) => {
                                            downloads.set_loader(built.resource_request_client());
                                            renderer_output = Some(built.subscribe_viewport_actions());
                                            browser = Some(built);
                                        }
                                        Err(error) => {
                                            tab.state.send_modify(|state| state.error = Some(error));
                                            continue;
                                        }
                                    }
                                }
                                if let Some(browser) = &browser {
                                    tokio::task::spawn_local(run_tab(browser.clone(), Rc::clone(&downloads), tab));
                                }
                            }
                            action = download_commands.recv(), if !download_commands.is_closed() => {
                                if let Some(action) = action { downloads.command(action); }
                            }
                            job = engine_jobs.recv() => {
                                // No engine in this process: the job is dropped and its caller sees no answer.
                                if let (Some(job), Some(browser)) = (job, browser.as_ref()) {
                                    job(browser);
                                }
                            }
                            message = async {
                                match renderer_output.as_mut() {
                                    Some(output) => output.recv().await,
                                    None => pending().await,
                                }
                            }, if renderer_output.as_ref().is_some_and(|output| !output.is_closed()) => {
                                if let Some(RendererOutputTransportMessage::Publication(output)) = message {
                                    for record in output.into_records() {
                                        match record.into_parts().1 {
                                            RendererOutputItem::OwnerAction(RendererOwnerAction::Download(activation)) => {
                                                downloads.start(activation);
                                            }
                                            RendererOutputItem::OwnerAction(RendererOwnerAction::Popup(activation)) => {
                                                let _ = events.send(BrowserEvent::Popup(Box::new(activation.into_parts())));
                                            }
                                            RendererOutputItem::OwnerAction(RendererOwnerAction::JavaScriptDialog(dialog))
                                                if dialog.dialog_type() == "print" =>
                                            {
                                                // `window.print()`: the window shows its print dialog.
                                                let _ = events.send(BrowserEvent::PrintRequested {
                                                    remote_key: None,
                                                    document: Some(dialog.source_document()),
                                                });
                                            }
                                            RendererOutputItem::OwnerAction(RendererOwnerAction::CloseAuxiliaryWindow(window)) => {
                                                let _ = events.send(BrowserEvent::ClosePopup(window));
                                            }
                                            // DevTools: what V8 told an open inspector session.
                                            RendererOutputItem::Observation(
                                                aries_core::RendererProtocolObservation::RuntimeInspector(batch),
                                            ) => crate::host_inspector::deliver_observation(batch),
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                    }
                    drop(renderer_output);
                    download_commands.close();
                    while let Ok(command) = download_commands.try_recv() {
                        downloads.command(command);
                    }
                    downloads.shutdown().await;
                });
            })
            .context("start browser host thread")?;
        Ok((
            Self {
                routes,
                tabs: sender,
                follow_display: max_fps.is_none(),
                remote,
                profile: remote_profile,
                downloads: client,
                worker: RefCell::new(Some((shutdown, worker))),
            },
            event_rx,
        ))
    }

    pub fn shutdown(&self) {
        if self.remote {
            aries_core::cookie_hub::flush();
        }
        let worker = self.worker.borrow_mut().take();
        if let Some((shutdown, worker)) = worker {
            let _ = shutdown.send(());
            if worker.join().is_err() {
                eprintln!("Browser host failed while shutting down");
            }
        }
    }

    /// Adds a window: returns its number and the receiver for the events of
    /// its tabs (popups, page-closed and page-activate requests). Open its tabs with
    /// the `*_in` functions. The receiver of `start` belongs to window 0.
    pub fn new_window(&self) -> (u64, mpsc::UnboundedReceiver<BrowserEvent>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut routes = self.routes.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = routes.next;
        routes.next += 1;
        routes.senders.insert(id, sender);
        (id, receiver)
    }

    /// Forgets a window that closed. Events for its tabs go to window 0.
    pub fn close_window(&self, window: u64) {
        let mut routes = self.routes.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if window != 0 {
            routes.senders.remove(&window);
        }
        if routes.active == window {
            routes.active = 0;
        }
    }

    /// The window that gets events no tab owns (popups of in-process pages).
    pub fn set_active_window(&self, window: u64) {
        self.routes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).active = window;
    }

    pub fn open_tab(&self) -> Result<TabConnection> {
        self.open_tab_in(None)
    }

    /// Opens a tab whose events go to `window` (`None`: the active window).
    pub fn open_tab_in(&self, window: Option<u64>) -> Result<TabConnection> {
        // After repeated renderer start failures the pages run in this process.
        if self.remote && !aries_process::flags::renderers_given_up() {
            return self.open_viewport(TabPage::Remote(self.profile.clone()), window);
        }
        self.open_viewport(TabPage::New(RendererPageWindowIdentity::default()), window)
    }

    pub fn open_popup(&self, popup: Box<RendererPopupActivationParts>) -> Result<TabConnection> {
        self.open_popup_in(None, popup)
    }

    pub fn open_popup_in(&self, window: Option<u64>, popup: Box<RendererPopupActivationParts>) -> Result<TabConnection> {
        self.open_viewport(TabPage::Popup(popup), window)
    }

    /// W20: a tab for a cross-site popup whose opener runs in another process.
    pub fn open_remote_opener_popup(&self, url: String, link: String) -> Result<TabConnection> {
        self.open_viewport(TabPage::RemoteOpener(self.profile.clone(), url, link), None)
    }

    /// W20: a tab for a popup that lives in its opener's renderer process.
    pub fn open_remote_popup(&self, popup: RemotePopup) -> Result<TabConnection> {
        self.open_viewport(TabPage::RemotePopup(self.profile.clone(), popup), None)
    }

    fn open_viewport(&self, page: TabPage, window: Option<u64>) -> Result<TabConnection> {
        let window_identity = match &page {
            TabPage::New(identity) => identity.clone(),
            TabPage::Popup(popup) => popup
                .window_identity()
                .context("popup has no Window identity")?,
            TabPage::Remote(_) | TabPage::RemotePopup(..) | TabPage::RemoteOpener(..) => RendererPageWindowIdentity::default(),
        };
        // W20: remote tabs get a number the window uses to find them again.
        let remote_key = matches!(page, TabPage::Remote(_) | TabPage::RemotePopup(..) | TabPage::RemoteOpener(..)).then(next_remote_key);
        let (commands, request_rx) = mpsc::unbounded_channel();
        let (state_tx, state) = watch::channel(TabState::default());
        let viewport = Arc::new(ViewportOutput::default());
        let (display_ticks, display_rx) = if self.follow_display {
            let (tx, rx) = watch::channel((0, Instant::now()));
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        self.tabs
            .send(OpenTab {
                commands: request_rx,
                state: state_tx,
                viewport: viewport.clone(),
                display_ticks: display_rx,
                page,
                remote_key,
                window,
            })
            .map_err(|_| anyhow::anyhow!("browser host is unavailable"))?;
        Ok(TabConnection {
            commands,
            state,
            viewport,
            display_ticks,
            window_identity,
            remote_key,
        })
    }
}

impl Drop for BrowserHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn next_viewport_update(
    stream: &mut Option<BufferedViewportFrames>,
) -> Option<ViewportUpdate> {
    match stream {
        Some(stream) => stream.changed().await.ok(),
        None => pending().await,
    }
}

type PendingNavigation = JoinHandle<Result<CompletedPageCommand>>;

async fn navigation_finished(task: &mut Option<PendingNavigation>) -> Result<CompletedPageCommand> {
    match task {
        Some(task) => task.await?,
        None => pending().await,
    }
}

fn start_favicon_load(
    browser: &Browser,
    navigation: &RendererViewportNavigation,
) -> Option<JoinHandle<Option<Arc<gpui::RenderImage>>>> {
    if navigation.favicon_urls.is_empty() {
        return None;
    }
    let browser = browser.clone();
    let navigation = navigation.clone();
    Some(tokio::task::spawn_local(async move {
        crate::favicon::load(&browser, &navigation).await
    }))
}

async fn run_tab(browser: Browser, downloads: Rc<Downloads>, mut tab: OpenTab) {
    let initial = tokio::time::timeout(Duration::from_secs(20), async {
        match tab.page {
            TabPage::New(identity) => browser.create_viewport_page(identity).await,
            TabPage::Popup(popup) => browser.adopt_viewport_page(&popup).await,
            // Remote tabs never reach run_tab (the host loop sends them to run_remote_tab).
            TabPage::Remote(_) | TabPage::RemotePopup(..) | TabPage::RemoteOpener(..) => {
                Err(anyhow::anyhow!("remote tab in the in-process runner"))
            }
        }
    })
    .await
    .context("opening the tab timed out")
    .and_then(|result| result);
    let mut page = match initial {
        Ok(page) => page,
        Err(error) => {
            tab.state
                .send_modify(|state| state.error = Some(format!("{error:#}")));
            return;
        }
    };
    let mut surface = None;
    // The window's own viewport, before DevTools device emulation changes it.
    let mut base_surface: Option<(ViewportSurface, u64)> = None;
    let mut emulation = crate::host_emulation::Emulation::default();
    let mut inspector = crate::host_inspector::TabInspector::default();
    let mut capture = None;
    let mut navigation = None;
    let mut favicon_task: Option<JoinHandle<Option<Arc<gpui::RenderImage>>>> = None;
    let mut queued = None;
    let mut activity = DocumentActivity::new(false, false);
    let _ = page.set_document_activity_async(activity).await;
    // Speculation-rules prerenders (hidden pages) and the page a swap replaced,
    // kept hidden for one Back step.
    let mut prerenders = prerender::Prerenders::default();
    let mut replaced: Option<Page> = None;
    // Only pages whose rule-set script answered the probe are probed again.
    let mut probe_page = true;
    let mut probe_clock = tokio::time::interval(prerender::PROBE_INTERVAL);
    probe_clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut navigation_updates = match page.subscribe_navigation_state().await {
        Ok(updates) => updates,
        Err(error) => {
            tab.state
                .send_modify(|state| state.error = Some(format!("{error:#}")));
            return;
        }
    };
    navigation_updates.mark_changed();
    // A new tab follows the window's color scheme from its first page.
    let scheme = COLOR_SCHEME.load(std::sync::atomic::Ordering::SeqCst);
    if scheme != 0
        && let Err(error) = page.set_emulated_media_async(&emulated_scheme(scheme)).await
    {
        eprintln!("Could not set the page color scheme: {error:#}");
    }

    // Shows `$next` in place of the current page: the old page is hidden and kept
    // for one Back step, the new one leaves prerendering (prerenderingchange) and
    // takes the activity, surface and navigation subscription.
    macro_rules! swap_in {
        ($next:expr) => {{
            let mut next: Page = $next;
            if let Some(task) = navigation.take() {
                task.abort();
            }
            let swapped = async {
                next.set_document_activity_async(activity).await?;
                let updates = next.subscribe_navigation_state().await?;
                anyhow::Ok(updates)
            }
            .await;
            match swapped {
                Ok(mut updates) => {
                    let mut old = std::mem::replace(&mut page, next);
                    capture = None;
                    let _ = old.set_document_activity_async(DocumentActivity::new(false, false)).await;
                    if let Some(previous) = replaced.replace(old) {
                        prerender::close_page(previous);
                    }
                    updates.mark_changed();
                    navigation_updates = updates;
                    if activity.visible {
                        if let Err(error) = refresh_capture(&mut page, &mut capture, surface, None, &tab.viewport).await {
                            eprintln!("Prerender activation failed to show: {error:#}");
                        }
                    }
                    tab.state.send_modify(|state| {
                        state.loading = false;
                        state.error = None;
                        state.pending_url = None;
                    });
                    true
                }
                Err(error) => {
                    eprintln!("Prerender activation failed: {error:#}");
                    prerender::close_page(next);
                    false
                }
            }
        }};
    }

    loop {
        // A new document has a new V8 inspector: DevTools sessions follow it.
        inspector.sync(&mut page);
        tokio::select! {
            _ = prerenders.next_finished() => {
                // Tell the page soon that a prerender is ready.
                probe_clock.reset_after(Duration::from_millis(30));
            }
            _ = probe_clock.tick(), if activity.visible && (probe_page || !prerenders.is_empty()) => {
                prerenders.expire();
                let shown = tab.state.borrow().navigation.as_ref().map(|navigation| navigation.url.clone());
                if let Some(shown) = shown {
                    let reply = prerender::probe(&mut page, &prerenders.ready_urls()).await;
                    probe_page = reply.present;
                    if let Some(target) = reply.activate.as_deref().and_then(|target| prerender::admissible(&shown, target)) {
                        match prerenders.take_ready(&target) {
                            Some(next) => { swap_in!(next); }
                            None => {
                                if let Ok(task) = start_navigation(&page, &tab.state, Some(target.to_string())) {
                                    navigation = Some(task);
                                }
                            }
                        }
                    }
                    for candidate in reply.prerender {
                        if let Some(url) = prerender::admissible(&shown, &candidate) {
                            prerenders.start(&browser, url, surface.map(|(surface, _)| surface));
                        }
                    }
                }
            }
            Ok(()) = navigation_updates.changed() => {
                let Some(next) = navigation_updates.borrow_and_update().clone() else { continue };
                tab.state.send_modify(|state| {
                    let document_changed = state.document != Some(next.document);
                    if document_changed
                        || state.navigation.as_ref().map(|nav| &nav.favicon_urls)
                            != Some(&next.navigation.favicon_urls)
                    {
                        if let Some(task) = favicon_task.take() {
                            task.abort();
                        }
                        state.favicon = None;
                        if activity.visible {
                            favicon_task = start_favicon_load(&browser, &next.navigation);
                        }
                    }
                    if document_changed {
                        state.editor = capture
                            .as_mut()
                            .and_then(BufferedViewportFrames::latest_state)
                            .filter(|frame| frame.document == next.document && activity.focused)
                            .and_then(|frame| frame.editor);
                    }
                    state.document = Some(next.document);
                    state.navigation = Some(next.navigation.clone());
                });
                prerenders.retain_for(&next.navigation.url);
                probe_page = true;
                // A link to a PDF opens in the viewer page.
                if let Some(viewer) = pdf_redirect(next.navigation.url.as_str()) {
                    if let Some(previous) = navigation.take() {
                        previous.abort();
                    }
                    if let Ok(task) = start_navigation(&page, &tab.state, Some(viewer)) {
                        navigation = Some(task);
                    }
                }
            }
            result = navigation_finished(&mut navigation) => {
                navigation = None;
                let result = result.and_then(|completion| page.finish_viewport_navigation(completion));
                // Development aid: ARIES_DEV_EVAL holds a script that runs after
                // each page load; its result goes to the session log.
                if result.is_ok()
                    && let Ok(script) = std::env::var("ARIES_DEV_EVAL")
                    && !script.is_empty()
                {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    let value = page.evaluate_runtime_expression_with_await_async(&script, true).await;
                    crate::crash_report::log(format!("dev eval: {value:?}"));
                }
                tab.state.send_modify(|state| {
                    state.loading = false;
                    if let Err(error) = result {
                        state.error = Some(format!("{error:#}"));
                    } else {
                        state.pending_url = None;
                    }
                });
            }
            icon = async {
                match favicon_task.as_mut() {
                    Some(task) => task.await.ok().flatten(),
                    None => pending().await,
                }
            } => {
                favicon_task = None;
                if let Some(icon) = icon {
                    tab.state.send_modify(|state| state.favicon = Some(icon));
                }
            }
            tick = async {
                if let Some(clock) = &mut tab.display_ticks
                    && clock.changed().await.is_ok()
                {
                    return *clock.borrow_and_update();
                }
                pending().await
            }, if activity.visible && capture.is_some() => {
                let (revision, time) = tick;
                let frame_span = aries_trace::timeline::span("devtools.timeline", "BeginMainThreadFrame");
                let _ = page.viewport_display_tick(revision, time).await;
                drop(frame_span);
            }
            event = next_viewport_update(&mut capture) => match event {
                Some(ViewportUpdate::StateChanged) => {
                    let Some(frame) = capture.as_mut().and_then(BufferedViewportFrames::latest_state) else { continue };
                    let editor = frame.editor.filter(|_| activity.focused);
                    tab.state.send_if_modified(|state| {
                        if state.document != Some(frame.document) || state.editor == editor {
                            return false;
                        }
                        state.editor = editor;
                        true
                    });
                }
                Some(ViewportUpdate::ResourceChanged) => { let _ = page.wake_viewport_frames().await; }
                None => { capture = None; }
            },
            command = async {
                match queued.take() {
                    Some(command) => Some(command),
                    None => tab.commands.recv().await,
                }
            } => {
                let Some(mut command) = command else { break };
                while let Ok(next) = tab.commands.try_recv() {
                    if command.superseded_by(&next) {
                        command = next;
                    } else {
                        queued = Some(next);
                        break;
                    }
                }
                let result = match command {
                    TabCommand::Navigate(target) => {
                        let ready = target
                            .as_deref()
                            .and_then(|target| url::Url::parse(target).ok())
                            .and_then(|url| prerenders.take_ready(&url));
                        if let Some(next) = ready {
                            swap_in!(next);
                            Ok(())
                        } else {
                            if let Some(previous) = navigation.take() {
                                previous.abort();
                            }
                            start_navigation(&page, &tab.state, target)
                                .map(|task| navigation = Some(task))
                        }
                    }
                    TabCommand::History(delta) => {
                        tab.state.send_modify(|state| state.error = None);
                        let at_start = tab.state.borrow().navigation.as_ref().is_some_and(|navigation| !navigation.can_go_back);
                        if delta < 0 && at_start && let Some(previous) = replaced.take() {
                            // Back from an activated prerender returns to the page it replaced.
                            swap_in!(previous);
                            if let Some(spent) = replaced.take() {
                                prerender::close_page(spent);
                            }
                            Ok(())
                        } else {
                            page.traverse_viewport_history(delta).await.map(drop)
                        }
                    }
                    TabCommand::SaveResource { url, document } => {
                        let client = browser.resource_request_client();
                        let downloads = Rc::clone(&downloads);
                        let document = document.or_else(|| {
                            tab.state
                                .borrow()
                                .navigation
                                .as_ref()
                                .map(|navigation| navigation.url.to_string())
                        });
                        tokio::task::spawn_local(async move {
                            let Some(document) =
                                document.and_then(|document| url::Url::parse(&document).ok())
                            else {
                                return;
                            };
                            let Ok(url) = url::Url::parse(&url) else { return };
                            let staging = renderer_staging_root().join("saved-resources");
                            let _ = fs::create_dir_all(&staging);
                            match crate::save_media::save_resource(
                                &client, &document, &url, "download", &staging,
                            )
                            .await
                            {
                                Ok(saved) => downloads.adopt_finished(
                                    &renderer_staging_root(),
                                    &saved.path,
                                    &saved.name,
                                    url.as_str(),
                                ),
                                Err(error) => {
                                    eprintln!("Aries: could not save the resource: {error}")
                                }
                            }
                        });
                        Ok(())
                    }
                    TabCommand::Stop => {
                        if let Some(navigation) = navigation.take() {
                            navigation.abort();
                        }
                        tab.state.send_modify(|state| {
                            state.loading = false;
                            state.pending_url = None;
                        });
                        page.stop_document_lifecycle_async().await
                    }
                    TabCommand::Viewport { surface: viewport, revision, pointer_position } => {
                        base_surface = Some((viewport, revision));
                        let viewport = emulation.surface(viewport);
                        surface = Some((viewport, revision));
                        prerenders.resize(viewport).await;
                        if activity.visible {
                            refresh_capture(&mut page, &mut capture, surface, pointer_position, &tab.viewport).await
                        } else {
                            Ok(())
                        }
                    }
                    TabCommand::Activity(next) => {
                        let visibility_changed = activity.visible != next.visible;
                        activity = next;
                        if !next.visible {
                            capture = None;
                            prerenders.clear();
                        }
                        if !next.focused {
                            tab.state.send_if_modified(|state| state.editor.take().is_some());
                        }
                        if let Err(error) = page.set_document_activity_async(next).await {
                            Err(error)
                        } else if visibility_changed && next.visible {
                            {
                                let state = tab.state.borrow();
                                if state.favicon.is_none() && favicon_task.is_none() {
                                    favicon_task = state.navigation.as_ref().and_then(|navigation| {
                                        start_favicon_load(&browser, navigation)
                                    });
                                }
                            }
                            refresh_capture(&mut page, &mut capture, surface, None, &tab.viewport).await
                        } else if next.focused {
                            refresh_editor(&mut page, &tab.state).await
                        } else {
                            Ok(())
                        }
                    }
                    TabCommand::Pointer(input) if activity.visible => {
                        if input.event == "mouseup" && !prerenders.is_empty() {
                            probe_clock.reset_after(Duration::from_millis(30));
                        }
                        let refresh = activity.focused && input.event != "mousemove";
                        match page.dispatch_viewport_pointer(input).await {
                            Ok(Some(outcome)) => {
                                if let Some(activation) = outcome.pending_download {
                                    downloads.start(activation);
                                }
                                if refresh { refresh_editor(&mut page, &tab.state).await } else { Ok(()) }
                            }
                            Ok(None) => Ok(()),
                            Err(error) => Err(error),
                        }
                    }
                    TabCommand::PointerPosition { viewport_revision, position } if activity.visible => {
                        page.set_viewport_pointer_position(viewport_revision, position).await
                    }
                    TabCommand::CancelPointer { document, viewport_revision } => {
                        page.cancel_viewport_pointer(document, viewport_revision).await
                    }
                    TabCommand::Wheel(input) if activity.visible || input.phase.is_terminal() => {
                        page.enqueue_viewport_wheel(input)
                    }
                    TabCommand::Key(input) if activity.focused => {
                        let enter = input.event == "keydown"
                            && input.key == "Enter"
                            && input.modifiers & 0b111 == 0;
                        let text = input.text.as_deref().or(enter.then_some("\r"));
                        let result = page.dispatch_key_event_with_outcome_async(
                            input.event, &input.key, &input.code, text.unwrap_or_default(),
                            input.modifiers, input.repeat, text.is_some(),
                        ).await.map(|outcome| {
                            if let Some(activation) = outcome.pending_download {
                                downloads.start(activation);
                            }
                        });
                        if result.is_ok() && input.event == "keydown" { refresh_editor(&mut page, &tab.state).await } else { result }
                    }
                    TabCommand::InsertText(text) if activity.focused => {
                        match page.insert_text_into_active_control_async(&text).await {
                            Ok(_) => refresh_editor(&mut page, &tab.state).await,
                            Err(error) => Err(error),
                        }
                    }
                    TabCommand::Edit(edit) => {
                        let sequence = edit.sequence;
                        match page.edit_viewport(edit).await {
                            Ok(reply) => {
                                tab.state.send_modify(|state| {
                                    state.editor_ack = Some(sequence);
                                    state.editor = reply.editor;
                                });
                                Ok(())
                            }
                            Err(error) => {
                                tab.state.send_modify(|state| {
                                    state.editor_ack = Some(sequence);
                                    state.editor = None;
                                });
                                Err(error)
                            }
                        }
                    }
                    TabCommand::Copy { document, reply } => {
                        match page.viewport_selected_text(document).await {
                            Ok(text) => { let _ = reply.send(text); Ok(()) }
                            Err(error) => Err(error),
                        }
                    }
                    TabCommand::Evaluate { script, reply } => {
                        let value = page.evaluate_runtime_expression_by_value_async(&script).await;
                        let _ = reply.send(value.map_err(|error| format!("{error:#}")));
                        Ok(())
                    }
                    TabCommand::Inspect { x, y, reply } => {
                        let script = format!("{CONTEXT_PROBE}({x},{y})");
                        let value = page.evaluate_runtime_expression_by_value_async(&script).await;
                        let _ = reply.send(value.map(|v| ContextTarget::from_probe(&v)).unwrap_or_default());
                        Ok(())
                    }
                    TabCommand::Print { request, reply } => {
                        let _ = reply.send(crate::print::run_print(&mut page, request).await);
                        Ok(())
                    }
                    TabCommand::ColorScheme(scheme) => {
                        let code = scheme_code(scheme);
                        COLOR_SCHEME.store(code, std::sync::atomic::Ordering::SeqCst);
                        page.set_emulated_media_async(&emulated_scheme(code)).await
                    }
                    TabCommand::Fullscreen(answer) => {
                        apply_fullscreen_answer(answer);
                        Ok(())
                    }
                    TabCommand::PermissionOverrides(entries) => {
                        remember_permission_overrides(&entries);
                        page.set_permission_overrides_async(&permission_registrations(entries)).await
                    }
                    TabCommand::Capture { full_page, reply } => {
                        let _ = reply.send(capture_png(&mut page, full_page).await);
                        Ok(())
                    }
                    TabCommand::DropFiles { document, position, paths, modifiers } if activity.visible => {
                        drop_files(&mut page, document, position, paths, modifiers).await
                    }
                    TabCommand::Touch(input) if activity.visible => {
                        let (_, x, y) = input.point;
                        match page.dispatch_touch_event_at_point_async(x, y, input.event, false).await {
                            Ok(_) => Ok(()),
                            Err(error) => Err(error),
                        }
                    }
                    TabCommand::CompositorWheel(input) => page.dispatch_compositor_wheel(input).await,
                    TabCommand::CompositorScroll { document, layer, offset } => {
                        page.apply_compositor_scroll(document, layer, offset).await
                    }
                    TabCommand::CompositorAnimationEvents(_) => page.wake_viewport_frames().await,
                    TabCommand::Inspector(crate::host_inspector::InspectorCommand::Attach { session, sink, reply }) => {
                        let _ = reply.send(inspector.attach(&mut page, session, sink));
                        Ok(())
                    }
                    TabCommand::Inspector(crate::host_inspector::InspectorCommand::Detach { session }) => {
                        inspector.detach(&mut page, &session);
                        Ok(())
                    }
                    TabCommand::DomDebugger { json, reply } => {
                        let _ = reply.send(dom_debugger(&mut page, &json).await);
                        Ok(())
                    }
                    TabCommand::Emulation { json, reply } => {
                        let applied = apply_emulation(&mut page, &json, &mut emulation).await;
                        if applied.is_ok()
                            && let Some((base, revision)) = base_surface
                        {
                            surface = Some((emulation.surface(base), revision));
                            if activity.visible {
                                let _ = refresh_capture(&mut page, &mut capture, surface, None, &tab.viewport).await;
                            }
                        }
                        let _ = reply.send(applied.map_err(|error| format!("{error:#}")));
                        Ok(())
                    }
                    _ => Ok(()),
                };
                if let Err(error) = result {
                    eprintln!("Browser command failed: {error:#}");
                }
            }
        }
    }
    if let Some(task) = navigation {
        task.abort();
    }
    if let Some(task) = favicon_task {
        task.abort();
    }
    inspector.close();
    prerenders.clear();
    if let Some(previous) = replaced {
        prerender::close_page(previous);
    }
}

/// A `DOMDebugger` request of the DevTools bridge, answered by the page's own
/// debugger: event listener and XHR breakpoints (kept per DevTools session) and
/// the list of event listeners of a V8 object. `op` says which.
async fn dom_debugger(page: &mut Page, json: &str) -> Result<serde_json::Value, String> {
    use aries_core::page::{
        RendererDomDebuggerEventListenerBreakpoint, RendererDomDebuggerEventListenersResolution,
        RendererDomDebuggerXhrBreakpoint,
    };
    let request: serde_json::Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let session = request["session"].as_str().map(str::to_owned);
    let enabled = request["enabled"].as_bool().unwrap_or(true);
    let text = |key: &str| request[key].as_str().map(str::to_owned);
    let failed = |error: anyhow::Error| format!("{error:#}");
    match request["op"].as_str() {
        Some("eventListener") => {
            let event_name = text("eventName").filter(|name| !name.is_empty()).ok_or("Event name is empty")?;
            let breakpoint = RendererDomDebuggerEventListenerBreakpoint::new(event_name, text("targetName"));
            let pending = page
                .start_dom_debugger_configure_event_listener_breakpoint(session, breakpoint, enabled)
                .map_err(failed)?;
            let completion = pending.wait().await.map_err(failed)?;
            page.finish_unit_runtime_page_command(completion, "DOMDebugger event listener breakpoint")
                .map_err(failed)?;
            Ok(serde_json::json!({}))
        }
        Some("xhr") => {
            let breakpoint = RendererDomDebuggerXhrBreakpoint::new(text("url").unwrap_or_default());
            let pending = page
                .start_dom_debugger_configure_xhr_breakpoint(session, breakpoint, enabled)
                .map_err(failed)?;
            let completion = pending.wait().await.map_err(failed)?;
            page.finish_unit_runtime_page_command(completion, "DOMDebugger XHR breakpoint")
                .map_err(failed)?;
            Ok(serde_json::json!({}))
        }
        Some("getEventListeners") => {
            let object = text("objectId").ok_or("objectId is required")?;
            let depth = request["depth"].as_i64().and_then(|depth| i32::try_from(depth).ok()).unwrap_or(1);
            let pierce = request["pierce"].as_bool().unwrap_or(false);
            let pending = page
                .start_dom_debugger_get_event_listeners(session, object, depth, pierce)
                .map_err(failed)?;
            let completion = pending.wait().await.map_err(failed)?;
            match page.finish_dom_debugger_get_event_listeners(completion).map_err(failed)? {
                RendererDomDebuggerEventListenersResolution::Found(listeners) => {
                    // `backendNodeId` is left out: the engine numbers nodes differently from the page agent.
                    let listeners: Vec<serde_json::Value> = listeners
                        .into_iter()
                        .map(|listener| {
                            let mut payload = serde_json::json!({
                                "type": listener.event_type,
                                "useCapture": listener.use_capture,
                                "passive": listener.passive,
                                "once": listener.once,
                                "scriptId": listener.script_id,
                                "lineNumber": listener.line_number,
                                "columnNumber": listener.column_number,
                            });
                            if let Some(handler) = listener.handler {
                                payload["handler"] = handler;
                            }
                            if let Some(original) = listener.original_handler {
                                payload["originalHandler"] = original;
                            }
                            payload
                        })
                        .collect();
                    Ok(serde_json::json!({"listeners": listeners}))
                }
                RendererDomDebuggerEventListenersResolution::InvalidRemoteObjectId(message) => Err(message),
            }
        }
        _ => Err("unknown DOMDebugger request".to_owned()),
    }
}

/// Takes a DevTools emulation state: media, touch points. The viewport size is
/// applied by the caller, which knows the window's own surface.
async fn apply_emulation(
    page: &mut Page,
    json: &str,
    current: &mut crate::host_emulation::Emulation,
) -> Result<()> {
    let next = crate::host_emulation::Emulation::parse(json).map_err(anyhow::Error::msg)?;
    // Without DevTools media the page follows the window's color scheme again.
    let mut media = next.media().cloned().unwrap_or_default();
    if media.color_scheme.is_none() {
        media.color_scheme = emulated_scheme(COLOR_SCHEME.load(std::sync::atomic::Ordering::SeqCst)).color_scheme;
    }
    page.set_emulated_media_async(&media).await?;
    page.set_navigator_overrides_async(&aries_core::protocol_types::NavigatorOverrides {
        max_touch_points: next.touch_points(),
        ..Default::default()
    })
    .await?;
    *current = next;
    Ok(())
}

fn start_navigation(
    page: &Page,
    state: &watch::Sender<TabState>,
    target: Option<String>,
) -> Result<PendingNavigation> {
    let pending = page.start_viewport_navigation(target.clone())?;
    state.send_modify(|state| {
        state.loading = true;
        state.error = None;
        state.pending_url = target;
    });
    Ok(tokio::task::spawn_local(pending.wait()))
}

/// A screenshot of the page as PNG bytes.
async fn capture_png(page: &mut Page, full_page: bool) -> Result<Vec<u8>, String> {
    use aries_core::page::{
        RendererCaptureScreenshotReply, RendererCaptureScreenshotRequest, RendererScreenshotRegion,
    };
    let request = RendererCaptureScreenshotRequest {
        region: if full_page { RendererScreenshotRegion::FullDocument } else { RendererScreenshotRegion::Viewport },
        ..RendererCaptureScreenshotRequest::viewport_png()
    };
    let pending = page
        .start_capture_screenshot_with_request(request)
        .map_err(|error| format!("{error:#}"))?;
    let completion = pending.wait().await.map_err(|error| format!("{error:#}"))?;
    match page.finish_capture_screenshot(completion).map_err(|error| format!("{error:#}"))? {
        RendererCaptureScreenshotReply::Captured(shot) => Ok(shot.bytes.to_vec()),
        RendererCaptureScreenshotReply::LayoutDisabled => Err("layout is turned off".to_owned()),
        RendererCaptureScreenshotReply::NoDocument => Err("there is no page to capture".to_owned()),
    }
}

async fn drop_files(
    page: &mut Page,
    document: RendererDocumentLifecycleIdentity,
    position: (f64, f64),
    paths: Vec<PathBuf>,
    modifiers: u8,
) -> Result<()> {
    let files = tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|path| {
                let name = path.file_name().context("drop has no file name")?;
                let name = name.to_string_lossy().into_owned();
                let metadata = fs::metadata(&path).context("read dropped file metadata")?;
                anyhow::ensure!(metadata.is_file(), "the dropped item is not a regular file");
                let mime_type = aries_web_mime::selected_file_mime_type(&name).to_owned();
                let last_modified = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0., |duration| duration.as_millis() as f64);
                Ok(RendererDraggedFile {
                    name,
                    mime_type,
                    bytes: fs::read(path).context("read dropped file")?,
                    last_modified,
                })
            })
            .collect::<Result<Vec<_>>>()
    })
    .await??;
    page.drop_viewport_files(document, position, files, modifiers)
        .await?;
    Ok(())
}

async fn refresh_editor(page: &mut Page, state: &watch::Sender<TabState>) -> Result<()> {
    let editor = page.viewport_editor().await?;
    state.send_if_modified(|state| {
        if state.editor == editor {
            return false;
        }
        state.editor = editor;
        true
    });
    Ok(())
}

async fn refresh_capture(
    page: &mut Page,
    capture: &mut Option<BufferedViewportFrames>,
    surface: Option<(ViewportSurface, u64)>,
    pointer_position: Option<(f64, f64)>,
    output: &Arc<ViewportOutput>,
) -> Result<()> {
    if let Some((surface, revision)) = surface {
        let layout = ViewportBuffers::layout_for(surface)?;
        // W20: inside a renderer process the engine paints straight into
        // shared memory the browser maps (no copy per frame).
        let buffers = if let Some(slots) = renderer_child_frame_slots(layout)? {
            ViewportBuffers::new_external(layout, slots)?
        } else {
            let size = gpui::size(layout.width.into(), layout.height.into());
            let storage = [
                gpui::BgraImage::reserve_pixels(size)?,
                gpui::BgraImage::reserve_pixels(size)?,
                gpui::BgraImage::reserve_pixels(size)?,
            ];
            ViewportBuffers::new(layout, storage)?
        };
        *capture = Some(
            page.subscribe_viewport_buffer_with_pointer(
                surface,
                revision,
                pointer_position,
                buffers,
                output.clone(),
            )
            .await?,
        );
    }
    Ok(())
}

// ===== W20 processes: renderer process per site ======================================
//
// Off unless the `process_per_site` setting or `ARIES_PROCESS_PER_SITE=1` is on
// (and `ARIES_NO_PROCESSES=1` is not set). Two halves:
// - `run_renderer_child`: the child process. It runs this file's in-process
//   `BrowserHost` with one tab and speaks `aries_process::renderer` over the
//   socket it was given, publishing pixels through shared memory.
// - `RemoteTab` and `run_remote_tab`: the browser side. `open_tab` hands the
//   window an ordinary `TabConnection`; `run_remote_tab` turns its `TabCommand`s
//   into renderer requests and the renderer's events into `TabState`, frames
//   (`ViewportOutput::publish_external`), popups, downloads and favicons.
//   One renderer process per tab and site; a cross-site navigation replaces it.

/// Folder where renderer processes put finished downloads (they may write
/// nowhere else). The browser moves the files out after checking them.
fn renderer_staging_root() -> PathBuf {
    crate::settings::cache_dir().join("renderer-downloads")
}

/// Removes the staging folders of renderer processes that no longer exist (a
/// renderer that was killed cannot clean up after itself).
fn clean_stale_staging() {
    let Ok(entries) = fs::read_dir(renderer_staging_root()) else { return };
    for entry in entries.flatten() {
        let alive = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
            .is_some_and(|pid| std::path::Path::new("/proc").join(pid.to_string()).exists());
        if !alive && let Err(error) = fs::remove_dir_all(entry.path()) {
            eprintln!("aries: could not remove {}: {error}", entry.path().display());
        }
    }
}

/// Remembers which numbers stand for which documents, so the browser sees small
/// counters instead of engine identities.
#[derive(Default)]
struct DocumentIds {
    seen: Vec<(RendererDocumentLifecycleIdentity, u64)>,
    next: u64,
}

impl DocumentIds {
    fn id(&mut self, document: RendererDocumentLifecycleIdentity) -> u64 {
        if let Some((_, number)) = self.seen.iter().find(|(known, _)| *known == document) {
            return *number;
        }
        self.next += 1;
        self.seen.push((document, self.next));
        if self.seen.len() > 8 {
            self.seen.remove(0);
        }
        self.next
    }
}

/// Sends one DevTools protocol message of session `session` to the browser.
/// A message too large for the browser to accept is replaced: an answer by an
/// error answer with the same id, a notification by nothing.
fn send_inspector_message(
    channel: &std::sync::Mutex<aries_ipc::Channel>,
    tab: u32,
    session: &str,
    text: String,
) {
    use aries_process::renderer::{MAX_INSPECTOR_MESSAGE, RendererEvent};
    let text = if text.len() <= MAX_INSPECTOR_MESSAGE {
        text
    } else {
        let id = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.get("id").cloned());
        match id {
            Some(id) => serde_json::json!({
                "id": id,
                "error": {"code": -32000, "message": "the answer is too large to send to DevTools"}
            })
            .to_string(),
            None => return,
        }
    };
    let _ = send_renderer_event(channel, tab, &RendererEvent::Inspector { session: session.to_owned(), text });
}

fn send_renderer_event(
    channel: &std::sync::Mutex<aries_ipc::Channel>,
    tab: u32,
    event: &aries_process::renderer::RendererEvent,
) -> bool {
    match channel.lock() {
        Ok(mut channel) => channel.send(&(tab, event.clone())).is_ok(),
        Err(_) => false,
    }
}

#[cfg(unix)]
fn send_renderer_event_with_fds(
    channel: &std::sync::Mutex<aries_ipc::Channel>,
    tab: u32,
    event: &aries_process::renderer::RendererEvent,
    fds: &[std::os::unix::io::RawFd],
) -> bool {
    match channel.lock() {
        Ok(mut channel) => channel.send_with_fds(&(tab, event.clone()), fds).is_ok(),
        Err(_) => false,
    }
}

fn static_pointer_event(name: &str) -> Option<&'static str> {
    match name {
        "mousedown" => Some("mousedown"),
        "mouseup" => Some("mouseup"),
        "mousemove" => Some("mousemove"),
        _ => None,
    }
}

fn static_key_event(name: &str) -> Option<&'static str> {
    match name {
        "keydown" => Some("keydown"),
        "keyup" => Some("keyup"),
        _ => None,
    }
}

/// The page icon as small BGRA pixels for the browser.
fn favicon_wire(image: &gpui::RenderImage) -> Option<aries_process::renderer::FaviconWire> {
    use aries_process::renderer::{FaviconWire, MAX_FAVICON_SIDE};
    let size = image.size(0);
    let (width, height) = (size.width.0 as u32, size.height.0 as u32);
    let bytes = image.as_bytes(0)?;
    (width > 0
        && height > 0
        && width <= MAX_FAVICON_SIDE
        && height <= MAX_FAVICON_SIDE
        && bytes.len() == width as usize * height as usize * 4)
        .then(|| FaviconWire { width, height, bgra: aries_ipc::Bytes(bytes.to_vec()) })
}

/// In a renderer process: the socket to the browser, used to announce new
/// frame slot sets. `None` in the browser process.
static CHILD_FRAME_CHANNEL: std::sync::OnceLock<Arc<std::sync::Mutex<aries_ipc::Channel>>> =
    std::sync::OnceLock::new();
static CHILD_FRAME_SET: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// One frame slot of a renderer process, painted by the engine in place.
struct ChildFrameSlot {
    id: u64,
    buffer: aries_ipc::SharedBuffer,
}

impl aries_core::page::ExternalPixelStorage for ChildFrameSlot {
    fn id(&self) -> u64 {
        self.id
    }
    fn bytes(&self) -> &[u8] {
        self.buffer.as_slice()
    }
    fn bytes_mut(&mut self) -> Option<&mut [u8]> {
        Some(self.buffer.as_mut_slice())
    }
}

/// Inside a renderer process, three new shared-memory slots for `layout`,
/// already announced to the browser. `None` in the browser process.
fn renderer_child_frame_slots(
    layout: aries_paint::RasterBufferLayout,
) -> Result<Option<[Box<dyn aries_core::page::ExternalPixelStorage>; 3]>> {
    let Some(channel) = CHILD_FRAME_CHANNEL.get() else {
        return Ok(None);
    };
    let set = CHILD_FRAME_SET.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let frames = {
        let mut channel = channel.lock().map_err(|_| anyhow::anyhow!("renderer channel is poisoned"))?;
        aries_process::renderer::FrameSet::create(&mut channel, set, layout.width, layout.height, layout.byte_len)
            .map_err(|error| anyhow::anyhow!("announce frame slots: {error}"))?
    };
    let mut slots = frames.slots.into_iter().enumerate().map(|(index, buffer)| {
        Box::new(ChildFrameSlot { id: aries_process::renderer::slot_id(set, index as u32), buffer })
            as Box<dyn aries_core::page::ExternalPixelStorage>
    });
    let (Some(a), Some(b), Some(c)) = (slots.next(), slots.next(), slots.next()) else {
        anyhow::bail!("frame slot set is incomplete");
    };
    Ok(Some([a, b, c]))
}

/// Cursor keywords in `CursorKind` declaration order (its `u8` values).
const CURSOR_KINDS: [aries_core::RendererViewportCursorKind; 36] = {
    use aries_core::RendererViewportCursorKind as K;
    [
        K::None, K::Default, K::Pointer, K::ContextMenu, K::Help, K::Progress, K::Wait, K::Cell,
        K::Crosshair, K::Text, K::VerticalText, K::Alias, K::Copy, K::Move, K::NoDrop,
        K::NotAllowed, K::Grab, K::Grabbing, K::EResize, K::NResize, K::NeResize, K::NwResize,
        K::SResize, K::SeResize, K::SwResize, K::WResize, K::EwResize, K::NsResize,
        K::NeswResize, K::NwseResize, K::ColResize, K::RowResize, K::AllScroll, K::ZoomIn,
        K::ZoomOut, K::Auto,
    ]
};

fn editor_wire(editor: &RendererViewportEditor) -> aries_process::renderer::EditorWire {
    let range = |range: &std::ops::Range<usize>| (range.start as u64, range.end as u64);
    aries_process::renderer::EditorWire {
        target: editor.target,
        revision: editor.revision,
        text: editor.text.clone(),
        password: editor.password,
        text_start: editor.text_start as u64,
        selection: range(&editor.selection),
        reversed: editor.reversed,
        marked: editor.marked.as_ref().map(range),
        caret_rect: editor.caret_rect,
        mark_rects: editor.mark_rects.iter().map(|(offset, rect)| (*offset as u64, *rect)).collect(),
    }
}

fn editor_from_wire(wire: aries_process::renderer::EditorWire) -> RendererViewportEditor {
    let range = |(start, end): (u64, u64)| start as usize..end as usize;
    RendererViewportEditor {
        target: wire.target,
        revision: wire.revision,
        text: wire.text,
        password: wire.password,
        text_start: wire.text_start as usize,
        selection: range(wire.selection),
        reversed: wire.reversed,
        marked: wire.marked.map(range),
        caret_rect: wire.caret_rect,
        mark_rects: wire.mark_rects.into_iter().map(|(offset, rect)| (offset as usize, rect)).collect(),
    }
}

fn edit_action_wire(action: aries_core::RendererViewportEditAction) -> aries_process::renderer::EditActionWire {
    use aries_core::RendererViewportEditAction as Action;
    use aries_process::renderer::EditActionWire as Wire;
    let range = |range: std::ops::Range<usize>| (range.start as u64, range.end as u64);
    match action {
        Action::Compose { range: r, text, selection } => {
            Wire::Compose { range: r.map(range), text, selection: selection.map(range) }
        }
        Action::Commit { range: r, text } => Wire::Commit { range: r.map(range), text },
        Action::Paste { text } => Wire::Paste { text },
        Action::Finish => Wire::Finish,
        Action::Cancel => Wire::Cancel,
    }
}

fn edit_action_from_wire(action: aries_process::renderer::EditActionWire) -> aries_core::RendererViewportEditAction {
    use aries_core::RendererViewportEditAction as Action;
    use aries_process::renderer::EditActionWire as Wire;
    let range = |(start, end): (u64, u64)| start as usize..end as usize;
    match action {
        Wire::Compose { range: r, text, selection } => {
            Action::Compose { range: r.map(range), text, selection: selection.map(range) }
        }
        Wire::Commit { range: r, text } => Action::Commit { range: r.map(range), text },
        Wire::Paste { text } => Action::Paste { text },
        Wire::Finish => Action::Finish,
        Wire::Cancel => Action::Cancel,
    }
}

/// W20: in a renderer process, the document-start script with the
/// cross-process window stand-ins (`remote_window.js`).
static CHILD_REMOTE_SCRIPT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

// ---- Renderer side: permissions and blocker lists --------------------------------------

/// Questions a renderer asked the browser and has not had answered yet.
struct ChildPermissions {
    next: std::sync::atomic::AtomicU64,
    waiting: std::sync::Mutex<std::collections::HashMap<u64, std::sync::mpsc::Sender<bool>>>,
}

fn child_permissions() -> &'static ChildPermissions {
    static STATE: std::sync::OnceLock<ChildPermissions> = std::sync::OnceLock::new();
    STATE.get_or_init(|| ChildPermissions {
        next: std::sync::atomic::AtomicU64::new(1),
        waiting: std::sync::Mutex::default(),
    })
}

/// Asks the browser whether `origin` may use the permissions `kinds`
/// (`PERMISSION_*` codes) and waits for the answer (two minutes at most; no
/// answer is a no). `None` when the browser cannot be reached.
fn child_ask_permission(origin: &str, kinds: Vec<u8>) -> Option<bool> {
    use aries_process::renderer::{PROCESS_TAB, RendererEvent};
    let channel = CHILD_FRAME_CHANNEL.get()?;
    let state = child_permissions();
    let id = state.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (reply, answer) = std::sync::mpsc::channel();
    state.waiting.lock().ok()?.insert(id, reply);
    let sent = send_renderer_event(
        channel,
        PROCESS_TAB,
        &RendererEvent::PermissionAsk { id, origin: origin.to_owned(), kinds },
    );
    if !sent {
        if let Ok(mut waiting) = state.waiting.lock() {
            waiting.remove(&id);
        }
        return None;
    }
    let result = answer.recv_timeout(Duration::from_secs(120));
    if let Ok(mut waiting) = state.waiting.lock() {
        waiting.remove(&id);
    }
    Some(result.unwrap_or(false))
}

/// The browser's answer to a `PermissionAsk`.
fn child_permission_answer(id: u64, allow: bool) {
    let reply = child_permissions().waiting.lock().ok().and_then(|mut waiting| waiting.remove(&id));
    if let Some(reply) = reply {
        let _ = reply.send(allow);
    }
}

/// Device choices a renderer asked the browser for and has not had answered yet.
fn child_device_waiters() -> &'static std::sync::Mutex<std::collections::HashMap<u64, std::sync::mpsc::Sender<Option<String>>>> {
    static WAITERS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u64, std::sync::mpsc::Sender<Option<String>>>>> =
        std::sync::OnceLock::new();
    WAITERS.get_or_init(Default::default)
}

/// Asks the browser's device chooser and waits (three minutes at most).
fn child_choose_device(origin: &str, kind: &str, candidates: Vec<(String, (String, String))>) -> Option<String> {
    use aries_process::renderer::{PROCESS_TAB, RendererEvent};
    let channel = CHILD_FRAME_CHANNEL.get()?;
    let id = child_permissions().next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (reply, answer) = std::sync::mpsc::channel();
    child_device_waiters().lock().ok()?.insert(id, reply);
    let sent = send_renderer_event(
        channel,
        PROCESS_TAB,
        &RendererEvent::DeviceChoose { id, origin: origin.to_owned(), kind: kind.to_owned(), candidates },
    );
    let picked = if sent { answer.recv_timeout(Duration::from_secs(180)).ok().flatten() } else { None };
    if let Ok(mut waiting) = child_device_waiters().lock() {
        waiting.remove(&id);
    }
    picked
}

/// The browser's answer to a `DeviceChoose`.
fn child_device_chosen(id: u64, key: Option<String>) {
    let reply = child_device_waiters().lock().ok().and_then(|mut waiting| waiting.remove(&id));
    if let Some(reply) = reply {
        let _ = reply.send(key);
    }
}

/// Device requests (MIDI, gamepads, XR, USB and the like) of a renderer's
/// pages: the browser decides, as for pages in the browser process. Kinds
/// with candidates (USB, HID, serial, Bluetooth) use the browser's device
/// chooser; the others its bubble.
struct ChildDevicePrompts;

impl aries_devices::DevicePermissionProvider for ChildDevicePrompts {
    fn decide(&self, request: &aries_devices::DeviceRequest) -> aries_devices::DeviceDecision {
        use aries_devices::{DeviceDecision, DeviceKind};
        use aries_process::renderer::{PERMISSION_DEVICES, PERMISSION_MIDI, PERMISSION_SENSORS};
        if !request.candidates.is_empty() {
            let candidates: Vec<(String, (String, String))> = request
                .candidates
                .iter()
                .take(256)
                .map(|candidate| {
                    let cut = |text: &str| text.chars().take(200).collect::<String>();
                    (candidate.key.clone(), (cut(&candidate.name), cut(&candidate.detail)))
                })
                .filter(|(key, _)| key.len() <= 256)
                .collect();
            let kind = crate::browser::device_kind_label(request.kind);
            return match child_choose_device(&request.origin, kind, candidates) {
                // Only a key this process offered counts.
                Some(key) if request.candidates.iter().any(|candidate| candidate.key == key) => DeviceDecision::Grant(vec![key]),
                _ => DeviceDecision::Deny,
            };
        }
        let kind = match request.kind {
            DeviceKind::Midi => PERMISSION_MIDI,
            DeviceKind::Gamepad | DeviceKind::Xr => PERMISSION_SENSORS,
            _ => PERMISSION_DEVICES,
        };
        match child_ask_permission(&request.origin, vec![kind]) {
            Some(true) => DeviceDecision::Grant(Vec::new()),
            _ => DeviceDecision::Deny,
        }
    }
}

/// Routes the permission questions of this renderer's pages (camera,
/// microphone, location, notifications, clipboard, devices) to the browser,
/// which owns the saved decisions and the prompt bubble.
fn install_child_permission_handlers() {
    use aries_process::renderer::{
        PERMISSION_CAMERA, PERMISSION_CLIPBOARD_READ, PERMISSION_GEOLOCATION, PERMISSION_MICROPHONE,
        PERMISSION_NOTIFICATIONS,
    };
    aries_desktop_bridge::permissions::set_prompter(|origin, name| {
        let kind = match name {
            "notifications" => PERMISSION_NOTIFICATIONS,
            "geolocation" => PERMISSION_GEOLOCATION,
            "clipboard-read" => PERMISSION_CLIPBOARD_READ,
            "microphone" => PERMISSION_MICROPHONE,
            _ => return None,
        };
        child_ask_permission(origin, vec![kind])
    });
    aries_capture::set_permission_handler(|origin, kinds| {
        use aries_capture::PermissionKind as Capture;
        let codes: Vec<u8> = kinds
            .iter()
            .filter_map(|kind| match kind {
                Capture::Camera => Some(PERMISSION_CAMERA),
                Capture::Microphone => Some(PERMISSION_MICROPHONE),
                Capture::Screen => None,
            })
            .collect();
        // Screen sharing is asked by the desktop portal's own picker.
        if codes.is_empty() {
            return true;
        }
        child_ask_permission(origin, codes).unwrap_or(false)
    });
    aries_devices::set_permission_provider(Arc::new(ChildDevicePrompts));
}

/// The ad and tracker blocker lives in the process that loaded its lists.
/// Renderer processes read the compiled lists the browser keeps in the cache
/// folder and follow the settings file: the "Block ads" switch, paused sites
/// and hand-picked hidden elements. Checked every two seconds, and only
/// applied when something changed.
fn start_child_content_blocker_sync() {
    let cache = crate::settings::cache_dir().join("content-blocking").join("engine.dat");
    let settings_file = crate::settings::config_dir().join("settings.json");
    let sites_file = crate::settings::config_dir().join("blocker-sites.json");
    let spawned = thread::Builder::new().name("aries-blocker-sync".into()).spawn(move || {
        let modified = |path: &std::path::Path| fs::metadata(path).and_then(|meta| meta.modified()).ok();
        let (mut lists_at, mut settings_at, mut sites_at) = (None, None, None);
        let mut first = true;
        loop {
            let now = modified(cache.as_path());
            if now.is_some() && now != lists_at {
                if let Ok(bytes) = fs::read(&cache)
                    && aries_core::content_blocker::install_serialized(&bytes)
                {
                    lists_at = now;
                }
            }
            let now = modified(settings_file.as_path());
            if first || now != settings_at {
                settings_at = now;
                // The default is on; a missing or unreadable file keeps it.
                let enabled = fs::read(&settings_file)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .and_then(|value| value.get("block_ads").and_then(serde_json::Value::as_bool))
                    .unwrap_or(true);
                aries_core::content_blocker::set_enabled(enabled);
            }
            let now = modified(sites_file.as_path());
            if first || now != sites_at {
                sites_at = now;
                apply_child_blocker_sites(&sites_file);
            }
            first = false;
            thread::sleep(Duration::from_secs(2));
        }
    });
    if let Err(error) = spawned {
        eprintln!("aries: could not start the blocker sync thread: {error}");
    }
}

/// Paused sites and hand-picked hides from `blocker-sites.json`, the same
/// file and fields the browser process writes (`content_blocking.rs`).
fn apply_child_blocker_sites(path: &std::path::Path) {
    let value = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .unwrap_or_default();
    let text = |entry: &serde_json::Value, key: &str| entry.get(key).and_then(serde_json::Value::as_str).map(str::to_owned);
    let paused: Vec<String> = value
        .get("paused")
        .and_then(serde_json::Value::as_array)
        .map(|sites| sites.iter().filter_map(|site| site.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    aries_core::content_blocker::set_paused_sites(paused);
    let mut by_site: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
    let mut known_sites = Vec::new();
    for hide in value.get("hides").and_then(serde_json::Value::as_array).into_iter().flatten() {
        let Some(site) = text(hide, "site") else { continue };
        known_sites.push(site.clone());
        let enabled = hide.get("enabled").and_then(serde_json::Value::as_bool).unwrap_or(true);
        if let (true, Some(selector)) = (enabled, text(hide, "selector")) {
            by_site.entry(site).or_default().push(selector);
        }
    }
    for site in known_sites {
        if !by_site.contains_key(&site) {
            aries_core::content_blocker::set_personal_hides(&site, Vec::new());
        }
    }
    for (site, selectors) in by_site {
        aries_core::content_blocker::set_personal_hides(&site, selectors);
    }
}

/// How often a renderer tab drains its page's window-stand-in queue: fast
/// right after traffic, slow when idle.
const REMOTE_POLL_ACTIVE: Duration = Duration::from_millis(16);
const REMOTE_POLL_IDLE: Duration = Duration::from_millis(150);
/// How long a cross-site `open` waits for its native popup to be seen.
const REMOTE_OPEN_GRACE: Duration = Duration::from_secs(2);

/// Entry point of `aries --aries-helper=renderer --site=<key> [--profile-dir=<dir>]`.
///
/// Hosts the tabs of one site: the first tab, plus popups its pages open
/// (they stay here so `window.opener` keeps working).
pub fn run_renderer_child() -> Result<()> {
    use aries_process::renderer::{
        FIRST_TAB, PROCESS_TAB, RendererEvent, RendererRequest, RequestEnvelope,
    };

    let stream = aries_sandbox::helper_socket(aries_process::HELPER_FD)?;
    let profile = aries_process::net::helper_arg("--profile-dir=").map(PathBuf::from);
    // W20: cross-process window stand-ins for this process's pages.
    let site = aries_process::net::helper_arg("--site=").unwrap_or_default();
    let opener_link = aries_process::net::helper_arg("--opener-link=")
        .filter(|link| crate::remote_window::valid_link(link));
    // Windows the tab opened before it moved to this process (name -> link).
    let named_windows = aries_process::net::helper_arg("--named-windows=")
        .map(|text| crate::remote_window::decode_named_windows(&text))
        .unwrap_or_default();
    let _ = CHILD_REMOTE_SCRIPT.set(crate::remote_window::document_start_script(
        &site,
        opener_link.as_deref(),
        &named_windows,
    ));
    // Sandbox first, before the host thread or any engine thread exists.
    crate::sandbox::init_renderer(profile.as_deref());
    install_child_permission_handlers();
    start_child_content_blocker_sync();
    // One cookie jar for every tab: this process's jar reports its changes to the
    // browser (sent from a thread of their own: the jar is locked while it reports).
    let (cookie_tx, cookie_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    aries_core::cookie_hub::install_renderer_sink(move |bytes| {
        let _ = cookie_tx.send(bytes);
    });
    crate::configure_v8_caches(
        profile
            .as_deref()
            .is_some_and(crate::page_commands::shell::is_private_profile),
        false,
    );
    // Downloads finish into a staging folder this process may write to; the
    // browser moves them to the real download folder.
    let staging = renderer_staging_root().join(std::process::id().to_string());
    fs::create_dir_all(&staging).context("create the renderer staging folder")?;
    let (host, mut browser_events) = BrowserHost::start_with_download_directory(profile, staging.clone(), None)?;
    let first = host.open_tab()?;

    let mut reader = aries_ipc::Channel::new(stream.try_clone()?);
    // Requests are small, except dropped files, which the browser caps at 48 MiB.
    reader.set_max_frame(64 * 1024 * 1024);
    let writer = Arc::new(std::sync::Mutex::new(aries_ipc::Channel::new(stream)));
    // From now on the engine paints viewports into shared slots (see refresh_capture).
    let _ = CHILD_FRAME_CHANNEL.set(writer.clone());
    {
        let writer = writer.clone();
        let _ = thread::Builder::new().name("aries-cookie-sender".into()).spawn(move || {
            for bytes in cookie_rx {
                if bytes.len() > aries_process::renderer::MAX_COOKIE_CHANGE {
                    continue;
                }
                let sent = send_renderer_event(
                    &writer,
                    PROCESS_TAB,
                    &RendererEvent::CookieChange { bytes: aries_ipc::Bytes(bytes) },
                );
                if !sent {
                    break;
                }
            }
        });
    }
    let (requests_tx, mut requests_rx) = mpsc::unbounded_channel::<RequestEnvelope>();
    thread::Builder::new()
        .name("aries-renderer-requests".into())
        .spawn(move || {
            loop {
                match reader.recv::<RequestEnvelope>() {
                    Ok(request) => {
                        if requests_tx.send(request).is_err() {
                            break;
                        }
                    }
                    // The browser went away or sent garbage: stop.
                    Err(_) => {
                        let _ = requests_tx.send((PROCESS_TAB, RendererRequest::Shutdown));
                        break;
                    }
                }
            }
        })
        .context("start the renderer request thread")?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start the renderer runtime")?;
    let host_ref = &host;
    let child_staging = staging.clone();
    let mut download_entries = host.downloads.entries.clone();
    let tabs_set = LocalSet::new();
    tabs_set.block_on(&runtime, async move {
        // Slots lent to the browser, by storage id, until it releases them.
        let lent: Rc<RefCell<std::collections::HashMap<u64, aries_core::page::ViewportFrameLease>>> =
            Rc::default();
        // Each tab: its request queue and its Window identity (for popups).
        let mut tabs: std::collections::HashMap<u32, (mpsc::UnboundedSender<aries_process::renderer::RendererRequest>, RendererPageWindowIdentity)> =
            std::collections::HashMap::new();
        let mut next_tab = FIRST_TAB;
        // The tab that last had focus: a fullscreen request goes to its window.
        let mut focused_tab = FIRST_TAB;
        let mut announced = std::collections::HashSet::<u64>::new();
        let mut progress_sent = std::collections::HashMap::<u64, (u64, bool, Option<u64>)>::new();
        // W20: ids of cross-site popups a native popup unlocked (see above).
        let remote_opens: Rc<RefCell<std::collections::HashSet<String>>> = Rc::default();
        let start_tab = |tab: u32, connection: TabConnection| {
            let (sender, receiver) = mpsc::unbounded_channel();
            let identity = connection.window_identity.clone();
            tokio::task::spawn_local(child_tab(
                tab,
                connection,
                receiver,
                writer.clone(),
                lent.clone(),
                child_staging.clone(),
                remote_opens.clone(),
            ));
            (sender, identity)
        };
        tabs.insert(FIRST_TAB, start_tab(FIRST_TAB, first));
        let _ = send_renderer_event(&writer, PROCESS_TAB, &RendererEvent::Ready);
        download_entries.mark_changed();

        loop {
            tokio::select! {
                request = requests_rx.recv() => {
                    let Some((tab, request)) = request else { break };
                    match request {
                        RendererRequest::Shutdown => break,
                        RendererRequest::FullscreenDone { request, ok } => {
                            apply_fullscreen_answer(FullscreenAnswer::Done { request, ok });
                        }
                        RendererRequest::FullscreenExited => apply_fullscreen_answer(FullscreenAnswer::Exited),
                        RendererRequest::Activity { focused: true, visible } if visible => {
                            focused_tab = tab;
                            if let Some((queue, _)) = tabs.get(&tab) {
                                let _ = queue.send(RendererRequest::Activity { focused: true, visible });
                            }
                        }
                        RendererRequest::PermissionAnswer { id, allow } => child_permission_answer(id, allow),
                        RendererRequest::DeviceChosen { id, key } => child_device_chosen(id, key),
                        RendererRequest::DownloadControl { id, action } => {
                            use crate::downloads::DownloadCommand as Command;
                            host_ref.downloads.send(match action {
                                0 => Command::Pause(id),
                                1 => Command::Resume(id),
                                _ => Command::Cancel(id),
                            });
                        }
                        RendererRequest::CookieSnapshot { bytes } => {
                            if !aries_core::cookie_hub::apply_renderer_snapshot(&bytes.0) {
                                eprintln!("aries: refused a malformed cookie snapshot");
                            }
                        }
                        RendererRequest::CookieChange { bytes } => {
                            let _ = aries_core::cookie_hub::apply_renderer_change(&bytes.0);
                        }
                        RendererRequest::SiteStorageList { id } => {
                            let answer = with_engine(|browser| browser.site_storage_origins().unwrap_or_default());
                            let writer = writer.clone();
                            tokio::task::spawn_local(async move {
                                let mut origins = answer.await.unwrap_or_default();
                                origins.truncate(aries_process::renderer::MAX_SITE_STORAGE_ORIGINS);
                                let _ = send_renderer_event(&writer, PROCESS_TAB, &RendererEvent::SiteStorage { id, origins });
                            });
                        }
                        RendererRequest::SiteStorageClear { id, origins } => {
                            let answer = with_engine(move |browser| {
                                if let Err(error) = browser.clear_site_storage(&origins) {
                                    eprintln!("aries: could not clear site storage: {error:#}");
                                }
                            });
                            let writer = writer.clone();
                            tokio::task::spawn_local(async move {
                                let _ = answer.await;
                                let _ = send_renderer_event(&writer, PROCESS_TAB, &RendererEvent::SiteStorage { id, origins: Vec::new() });
                            });
                        }
                        RendererRequest::ReleaseFrame { set, slot } => {
                            // The browser stopped showing this slot: it may be painted again.
                            lent.borrow_mut().remove(&aries_process::renderer::slot_id(set, slot));
                        }
                        RendererRequest::CloseTab => {
                            // Dropping the queue ends the tab's task and closes its page.
                            tabs.remove(&tab);
                            if tabs.is_empty() {
                                break;
                            }
                        }
                        // DevTools commands go straight to their session: the tab's queue may be
                        // busy with a page that is paused at a breakpoint.
                        RendererRequest::Inspector {
                            session,
                            action: aries_process::renderer::INSPECTOR_DISPATCH,
                            text,
                        } => {
                            let _ = crate::host_inspector::dispatch(&session, text);
                        }
                        other => {
                            if let Some((queue, _)) = tabs.get(&tab) {
                                let _ = queue.send(other);
                            }
                        }
                    }
                }
                event = browser_events.recv(), if !browser_events.is_closed() => match event {
                    Some(BrowserEvent::Popup(popup)) => {
                        // W20: the native popup a cross-site `window.open` made to pass
                        // popup blocking. It only unlocks the remote popup with this id;
                        // the page itself opens in another process.
                        let remote_id = popup
                            .browsing_context_name
                            .as_ref()
                            .map(|name| name.get())
                            .and_then(|name| name.strip_prefix("__aries_remote_").map(str::to_owned))
                            .filter(|id| crate::remote_window::valid_link(id));
                        if let Some(id) = remote_id {
                            remote_opens.borrow_mut().insert(id);
                            if popup.pending_auxiliary_page.is_some() {
                                // Adopting and dropping frees the page the engine prepared.
                                drop(host_ref.open_popup(popup));
                            }
                            continue;
                        }
                        if popup.auxiliary_window.as_ref().is_some_and(|window| window.is_closed()) {
                            continue;
                        }
                        // A named window that already exists: bring it forward.
                        let existing = popup.browsing_context_name.as_ref().and_then(|name| {
                            tabs.iter().find_map(|(tab, (_, identity))| (identity.name() == name).then_some(*tab))
                        });
                        let background = popup.disposition == aries_core::page::RendererPopupDisposition::Background;
                        if let Some(tab) = existing {
                            if popup.navigation_requested && !background {
                                let _ = send_renderer_event(&writer, tab, &RendererEvent::Activate);
                            }
                        } else if popup.pending_auxiliary_page.is_some() {
                            // The popup starts in this process, next to its opener. An
                            // unnamed `window.open` carries its link in a marker name
                            // (`remote_window.js`); the browser links the popup to its opener
                            // so it can move to another process behind the opener's window object.
                            let raw_name = popup
                                .browsing_context_name
                                .as_ref()
                                .map(|name| name.get().to_string())
                                .unwrap_or_default();
                            let marked = raw_name
                                .strip_prefix(crate::remote_window::LOCAL_MARK)
                                .filter(|id| crate::remote_window::valid_link(id))
                                .map(str::to_owned);
                            let (link, name) = match marked {
                                Some(link) => (link, String::new()),
                                None => (String::new(), raw_name),
                            };
                            match host_ref.open_popup(popup) {
                                Ok(connection) => {
                                    if !link.is_empty() {
                                        // The popup's own first script also clears the marker;
                                        // this covers a blank first document.
                                        let (reply, _unused) = oneshot::channel();
                                        let _ = connection.commands.send(TabCommand::Evaluate {
                                            script: crate::remote_window::clear_marker_script(),
                                            reply,
                                        });
                                    }
                                    next_tab += 1;
                                    tabs.insert(next_tab, start_tab(next_tab, connection));
                                    let _ = send_renderer_event(
                                        &writer,
                                        next_tab,
                                        &RendererEvent::PopupOpened { tab: next_tab, background, link, name },
                                    );
                                }
                                Err(error) => eprintln!("aries: could not open a popup: {error:#}"),
                            }
                        } else {
                            // No page was prepared (noopener): the browser opens the address.
                            let url = if popup.url.is_empty() { "about:blank".to_owned() } else { popup.url.clone() };
                            let _ = send_renderer_event(&writer, PROCESS_TAB, &RendererEvent::Popup { url, background });
                        }
                    }
                    Some(BrowserEvent::ClosePopup(window)) => {
                        let closed = tabs.iter().find_map(|(tab, (_, identity))| {
                            (identity.auxiliary_window() == Some(&window)).then_some(*tab)
                        });
                        if let Some(tab) = closed {
                            let _ = send_renderer_event(&writer, tab, &RendererEvent::Closed);
                        }
                    }
                    Some(BrowserEvent::Fullscreen { request, enter, .. }) => {
                        let tab = if tabs.contains_key(&focused_tab) {
                            focused_tab
                        } else {
                            tabs.keys().min().copied().unwrap_or(FIRST_TAB)
                        };
                        let _ = send_renderer_event(&writer, tab, &RendererEvent::Fullscreen { request, enter });
                    }
                    Some(BrowserEvent::PrintRequested { .. }) => {
                        // A page asked to print. Its document is not tied to a tab
                        // here, so the process's only tab (the usual case: one
                        // site, one tab) or else its first one shows the dialog.
                        if let Some(tab) = tabs.keys().min().copied() {
                            let _ = send_renderer_event(&writer, tab, &RendererEvent::PrintRequested);
                        }
                    }
                    _ => {}
                },
                Ok(()) = download_entries.changed() => {
                    use crate::downloads::DownloadState as State;
                    let snapshot = download_entries.borrow_and_update().clone();
                    for entry in snapshot {
                        match &entry.state {
                            State::Downloading => {
                                let key = (entry.received, entry.paused, entry.total);
                                if progress_sent.get(&entry.id) != Some(&key) {
                                    progress_sent.insert(entry.id, key);
                                    let _ = send_renderer_event(&writer, PROCESS_TAB, &RendererEvent::DownloadProgress {
                                        id: entry.id,
                                        name: entry.name.clone(),
                                        source: entry.source.clone(),
                                        received: entry.received,
                                        total: entry.total.unwrap_or(0),
                                        paused: entry.paused,
                                        insecure: entry.insecure,
                                    });
                                }
                            }
                            State::Complete(path) | State::Held(path) => {
                                if announced.insert(entry.id) {
                                    progress_sent.remove(&entry.id);
                                    let _ = send_renderer_event(&writer, PROCESS_TAB, &RendererEvent::Download {
                                        id: entry.id,
                                        name: entry.name.clone(),
                                        source: entry.source.clone(),
                                        path: path.display().to_string(),
                                    });
                                }
                            }
                            State::Canceled | State::Failed(_) => {
                                if announced.insert(entry.id) {
                                    progress_sent.remove(&entry.id);
                                    let _ = send_renderer_event(&writer, PROCESS_TAB, &RendererEvent::DownloadEnded {
                                        id: entry.id,
                                        canceled: matches!(entry.state, State::Canceled),
                                        message: match &entry.state {
                                            State::Failed(message) => message.chars().take(400).collect(),
                                            _ => String::new(),
                                        },
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        // Ending every tab task closes the pages before the host stops.
        tabs.clear();
    });
    host.shutdown();
    let _ = fs::remove_dir_all(&staging);
    Ok(())
}

/// One tab inside a renderer process: turns the browser's requests into tab
/// commands and the tab's state and frames into events.
async fn child_tab(
    tab_number: u32,
    connection: TabConnection,
    mut requests: mpsc::UnboundedReceiver<aries_process::renderer::RendererRequest>,
    writer: Arc<std::sync::Mutex<aries_ipc::Channel>>,
    lent: Rc<RefCell<std::collections::HashMap<u64, aries_core::page::ViewportFrameLease>>>,
    staging: PathBuf,
    remote_opens: Rc<RefCell<std::collections::HashSet<String>>>,
) {
    use aries_process::renderer::{RendererEvent, RendererRequest, StateWire};

    // W20: draining the page's window-stand-in queue (remote_window.js).
    let mut remote_poll = Box::pin(tokio::time::sleep(REMOTE_POLL_IDLE));
    let mut remote_reply: Option<oneshot::Receiver<Result<serde_json::Value, String>>> = None;
    let mut remote_active_until = Instant::now();
    // `open` requests waiting for their native popup, with the time they arrived.
    let mut waiting_opens: Vec<(serde_json::Value, Instant)> = Vec::new();

    let commands = connection.commands.clone();
    let mut state_rx = connection.state.clone();
    let viewport = connection.viewport.clone();
    let mut frame_changes = viewport.subscribe();
    let mut documents = DocumentIds::default();
    let mut last_sent: Option<(u64, u64, u64)> = None;
    let mut last_commit: Option<(u64, u64)> = None;
    let mut last_animations: Option<Arc<[aries_compositor::AnimationSpec]>> = None;
    let mut compositor_store: Option<Arc<aries_core::page::compositor::LayerContentStore>> = None;
    let mut last_cursor: Option<(u8, RendererDocumentLifecycleIdentity, u64)> = None;
    let mut revision = 0u64;
    let mut last_state: Option<StateWire> = None;
    let mut last_icon: Option<Arc<gpui::RenderImage>> = None;
    let mut last_tick: Option<u64> = None;
    let mut drop_counter = 0u64;
    let mut last_pong = Instant::now().checked_sub(Duration::from_secs(2)).unwrap_or_else(Instant::now);
    let send = |event: &RendererEvent| send_renderer_event(&writer, tab_number, event);
    state_rx.mark_changed();

    loop {
        tokio::select! {
            () = &mut remote_poll, if remote_reply.is_none() => {
                let (reply, answer) = oneshot::channel();
                let script = "globalThis.__ariesRemoteDrain ? globalThis.__ariesRemoteDrain() : null".to_owned();
                if commands.send(TabCommand::Evaluate { script, reply }).is_ok() {
                    remote_reply = Some(answer);
                } else {
                    break;
                }
            }
            answer = async {
                match remote_reply.as_mut() {
                    Some(answer) => answer.await.ok(),
                    None => pending().await,
                }
            } => {
                remote_reply = None;
                let text = answer
                    .and_then(Result::ok)
                    .and_then(|value| probe_value(&value).as_str().map(str::to_owned));
                let mut forward = Vec::new();
                if let Some(text) = text
                    && let Ok(serde_json::Value::Array(messages)) = serde_json::from_str::<serde_json::Value>(&text)
                {
                    remote_active_until = Instant::now() + Duration::from_secs(2);
                    for message in messages {
                        if message.get("t").and_then(serde_json::Value::as_str) == Some("open") {
                            waiting_opens.push((message, Instant::now()));
                        } else {
                            forward.push(message);
                        }
                    }
                }
                // A cross-site open goes out only after its native popup passed
                // popup blocking (`remote_opens`); unmatched ones expire.
                let now = Instant::now();
                waiting_opens.retain(|(message, arrived)| {
                    let link = message.get("link").and_then(serde_json::Value::as_str).unwrap_or("");
                    if remote_opens.borrow_mut().remove(link) {
                        forward.push(message.clone());
                        return false;
                    }
                    now.duration_since(*arrived) < REMOTE_OPEN_GRACE
                });
                if !forward.is_empty() {
                    let json = serde_json::Value::Array(forward).to_string();
                    if !send(&RendererEvent::RemoteWindow { json }) {
                        break;
                    }
                }
                let delay = if Instant::now() < remote_active_until || !waiting_opens.is_empty() {
                    REMOTE_POLL_ACTIVE
                } else {
                    REMOTE_POLL_IDLE
                };
                remote_poll.as_mut().reset(tokio::time::Instant::now() + delay);
                // The page's script loop just answered: tell the browser it is alive.
                if last_pong.elapsed() >= Duration::from_secs(1) {
                    last_pong = Instant::now();
                    if !send(&RendererEvent::Pong { id: 0 }) {
                        break;
                    }
                }
            }
            request = requests.recv() => {
                // The process closed this tab (`CloseTab`): drop the page.
                let Some(request) = request else { break };
                let document = state_rx.borrow().document;
                match request {
                    RendererRequest::Navigate { url } => { let _ = commands.send(TabCommand::Navigate(url)); }
                    RendererRequest::History { delta } => { let _ = commands.send(TabCommand::History(delta)); }
                    RendererRequest::Stop => { let _ = commands.send(TabCommand::Stop); }
                    RendererRequest::Viewport { surface, revision: next, pointer } => {
                        revision = next;
                        let surface = ViewportSurface {
                            inner_width: surface.inner_width,
                            inner_height: surface.inner_height,
                            outer_width: surface.outer_width,
                            outer_height: surface.outer_height,
                            device_pixel_ratio: surface.device_pixel_ratio,
                            screen_width: surface.screen_width,
                            screen_height: surface.screen_height,
                            screen_avail_width: surface.screen_avail_width,
                            screen_avail_height: surface.screen_avail_height,
                            window_x: surface.window_x,
                            window_y: surface.window_y,
                            ..ViewportSurface::default()
                        };
                        let _ = commands.send(TabCommand::Viewport { surface, revision, pointer_position: pointer });
                    }
                    RendererRequest::Activity { focused, visible } => {
                        let _ = commands.send(TabCommand::Activity(DocumentActivity::new(focused, visible)));
                    }
                    RendererRequest::Pointer { event, position, button, buttons, click_count, modifiers } => {
                        if let (Some(document), Some(event)) = (document, static_pointer_event(&event)) {
                            let _ = commands.send(TabCommand::Pointer(RendererViewportPointerInput {
                                document,
                                viewport_revision: revision,
                                position,
                                event,
                                button,
                                buttons,
                                click_count,
                                modifiers,
                            }));
                        }
                    }
                    RendererRequest::PointerPosition { position } => {
                        let _ = commands.send(TabCommand::PointerPosition { viewport_revision: revision, position });
                    }
                    RendererRequest::CancelPointer => {
                        if let Some(document) = document {
                            let _ = commands.send(TabCommand::CancelPointer { document, viewport_revision: revision });
                        }
                    }
                    RendererRequest::Wheel { position, buttons, delta, modifiers, phase, precise } => {
                        use aries_core::RendererViewportWheelPhase as Phase;
                        let phase = match phase {
                            1 => Phase::Started,
                            2 => Phase::Moved,
                            3 => Phase::Ended,
                            4 => Phase::Cancelled,
                            _ => Phase::Unspecified,
                        };
                        if let Some(document) = document {
                            let _ = commands.send(TabCommand::Wheel(RendererViewportWheelInput {
                                document,
                                viewport_revision: revision,
                                position,
                                buttons,
                                delta,
                                modifiers,
                                phase,
                                precise,
                            }));
                        }
                    }
                    RendererRequest::Key { event, key, code, text, modifiers, repeat } => {
                        if let Some(event) = static_key_event(&event) {
                            let _ = commands.send(TabCommand::Key(KeyInput { event, key, code, text, modifiers, repeat }));
                        }
                    }
                    RendererRequest::InsertText { text } => { let _ = commands.send(TabCommand::InsertText(text)); }
                    RendererRequest::ColorScheme { scheme } => {
                        let _ = commands.send(TabCommand::ColorScheme(match scheme {
                            1 => Some(false),
                            2 => Some(true),
                            _ => None,
                        }));
                    }
                    RendererRequest::PermissionOverrides { entries } => {
                        let entries = entries
                            .into_iter()
                            .map(|(origin, (permission, setting))| (origin, permission, setting))
                            .collect();
                        let _ = commands.send(TabCommand::PermissionOverrides(entries));
                    }
                    RendererRequest::Capture { id, full_page } => {
                        let (reply, answer) = oneshot::channel();
                        let _ = commands.send(TabCommand::Capture { full_page, reply });
                        let writer = writer.clone();
                        tokio::task::spawn_local(async move {
                            let png = match answer.await {
                                Ok(Ok(bytes)) if bytes.len() <= aries_process::renderer::MAX_CAPTURE_BYTES => {
                                    Some(aries_ipc::Bytes(bytes))
                                }
                                _ => None,
                            };
                            let _ = send_renderer_event(&writer, tab_number, &RendererEvent::Captured { id, png });
                        });
                    }
                    RendererRequest::Print { id, json } => {
                        let writer = writer.clone();
                        match serde_json::from_str::<crate::print::PrintRequest>(&json) {
                            Ok(request) => {
                                let (reply, answer) = oneshot::channel();
                                let _ = commands.send(TabCommand::Print { request, reply });
                                tokio::task::spawn_local(async move {
                                    let event = match answer.await {
                                        Ok(Ok(output)) => RendererEvent::Printed {
                                            id,
                                            message: String::new(),
                                            pdf: output.pdf.map(aries_ipc::Bytes),
                                            pages: output.pages as u32,
                                            thumbs: output
                                                .thumbs
                                                .iter()
                                                .map(|thumb| aries_ipc::Bytes(crate::print::pack_thumbnail(thumb)))
                                                .collect(),
                                        },
                                        Ok(Err(message)) => RendererEvent::Printed {
                                            id,
                                            message: message.chars().take(400).collect::<String>() + ".",
                                            pdf: None,
                                            pages: 0,
                                            thumbs: Vec::new(),
                                        },
                                        Err(_) => RendererEvent::Printed {
                                            id,
                                            message: "the page closed.".to_owned(),
                                            pdf: None,
                                            pages: 0,
                                            thumbs: Vec::new(),
                                        },
                                    };
                                    let _ = send_renderer_event(&writer, tab_number, &event);
                                });
                            }
                            Err(error) => {
                                let _ = send_renderer_event(
                                    &writer,
                                    tab_number,
                                    &RendererEvent::Printed {
                                        id,
                                        message: format!("bad print settings: {error}."),
                                        pdf: None,
                                        pages: 0,
                                        thumbs: Vec::new(),
                                    },
                                );
                            }
                        }
                    }
                    RendererRequest::Evaluate { id, script } => {
                        let (reply, answer) = oneshot::channel();
                        let _ = commands.send(TabCommand::Evaluate { script, reply });
                        let writer = writer.clone();
                        tokio::task::spawn_local(async move {
                            let (ok, text) = match answer.await {
                                Ok(Ok(value)) => (true, value.to_string()),
                                Ok(Err(message)) => (false, message),
                                Err(_) => (false, "the page closed".to_owned()),
                            };
                            let _ = send_renderer_event(&writer, tab_number, &RendererEvent::EvalResult { id, ok, text });
                        });
                    }
                    RendererRequest::DisplayTick { revision } => {
                        if let Some(ticks) = &connection.display_ticks {
                            let _ = ticks.send((revision, Instant::now()));
                        }
                    }
                    RendererRequest::DropFiles { position, modifiers, files } => {
                        // The renderer cannot read the user's files: write what the
                        // browser sent into the staging folder and drop those paths.
                        drop_counter += 1;
                        let folder = staging.join(format!("drop-{tab_number}-{drop_counter}"));
                        let mut paths = Vec::new();
                        if fs::create_dir_all(&folder).is_ok() {
                            for file in files {
                                let name = std::path::Path::new(&file.name)
                                    .file_name()
                                    .map(|name| name.to_owned());
                                if let Some(name) = name {
                                    let path = folder.join(name);
                                    if fs::write(&path, &file.bytes.0).is_ok() {
                                        paths.push(path);
                                    }
                                }
                            }
                        }
                        if let Some(document) = document && !paths.is_empty() {
                            let _ = commands.send(TabCommand::DropFiles { document, position, paths, modifiers });
                        }
                    }
                    RendererRequest::Edit { target, revision: edit_revision, sequence, previous, action } => {
                        if let Some(document) = document {
                            let _ = commands.send(TabCommand::Edit(RendererViewportEdit {
                                document,
                                target,
                                revision: edit_revision,
                                sequence,
                                previous,
                                action: edit_action_from_wire(action),
                            }));
                        }
                    }
                    RendererRequest::RemoteWindowDeliver { json } => {
                        // The JSON travels as a JS string literal and is parsed by the
                        // page script, so nothing in it is ever run as code.
                        let literal = serde_json::to_string(&json).unwrap_or_else(|_| "\"\"".to_owned());
                        let script = format!(
                            "globalThis.__ariesRemoteDeliver && globalThis.__ariesRemoteDeliver({literal})"
                        );
                        let (reply, _answer) = oneshot::channel();
                        let _ = commands.send(TabCommand::Evaluate { script, reply });
                        remote_active_until = Instant::now() + Duration::from_secs(2);
                    }
                    // Process-wide requests are handled by `run_renderer_child`.
                    RendererRequest::Shutdown
                    | RendererRequest::ReleaseFrame { .. }
                    | RendererRequest::CloseTab
                    | RendererRequest::PermissionAnswer { .. }
                    | RendererRequest::CookieSnapshot { .. }
                    | RendererRequest::CookieChange { .. }
                    | RendererRequest::DownloadControl { .. } => {}
                    RendererRequest::Compositor { bytes } => {
                        use aries_compositor::protocol::ToRenderer;
                        match <ToRenderer as aries_ipc::Wire>::from_bytes(&bytes.0) {
                            Ok(ToRenderer::Wheel { position, buttons, delta, modifiers, phase, precise }) => {
                                use aries_core::RendererViewportWheelPhase as Phase;
                                let phase = match phase {
                                    1 => Phase::Started,
                                    2 => Phase::Moved,
                                    3 => Phase::Ended,
                                    4 => Phase::Cancelled,
                                    _ => Phase::Unspecified,
                                };
                                if let Some(document) = document {
                                    let _ = commands.send(TabCommand::CompositorWheel(RendererViewportWheelInput {
                                        document,
                                        viewport_revision: revision,
                                        position,
                                        buttons,
                                        delta,
                                        modifiers,
                                        phase,
                                        precise,
                                    }));
                                }
                            }
                            Ok(ToRenderer::Scroll(report)) => {
                                if let Some(document) = document {
                                    if report.layer.0 == 0 {
                                        aries_core::post_compositor_root_scroll(
                                            document,
                                            (f64::from(report.offset.x), f64::from(report.offset.y)),
                                        );
                                    }
                                    let _ = commands.send(TabCommand::CompositorScroll {
                                        document,
                                        layer: report.layer.0,
                                        offset: (f64::from(report.offset.x), f64::from(report.offset.y)),
                                    });
                                }
                            }
                            Ok(ToRenderer::Animation(event)) => {
                                let _ = commands.send(TabCommand::CompositorAnimationEvents(vec![event]));
                            }
                            Ok(ToRenderer::TileRequest { request, document: _, layer, version, rect, scale, width, height }) => {
                                // Rastered off this task (CPU), answered from the worker.
                                let store = compositor_store.clone();
                                let writer = writer.clone();
                                tokio::task::spawn_blocking(move || {
                                    let job = aries_compositor::TileJob {
                                        key: aries_compositor::raster::TileKey {
                                            layer,
                                            level: 0,
                                            scale_q: 0,
                                            ix: 0,
                                            iy: 0,
                                        },
                                        document: 0,
                                        version,
                                        rect,
                                        scale,
                                        width,
                                        height,
                                    };
                                    let result = store
                                        .and_then(|store| store.get(layer, version))
                                        .ok_or(aries_compositor::RasterError::Stale)
                                        .and_then(|content| aries_core::page::compositor::raster_tile(&content, &job, false));
                                    let mut sent_shm = false;
                                    #[cfg(unix)]
                                    if let Ok(aries_compositor::TileBuffer {
                                        width,
                                        height,
                                        pixels: aries_compositor::TilePixels::Bgra(ref pixels),
                                    }) = result
                                        && let Ok(mut shm) = aries_ipc::SharedBuffer::create("aries-tile", pixels.len())
                                    {
                                        shm.as_mut_slice().copy_from_slice(pixels);
                                        let reply = aries_compositor::protocol::FromRenderer::TileReadyShm {
                                            request,
                                            width,
                                            height,
                                        };
                                        let bytes = aries_ipc::Bytes(aries_ipc::Wire::to_bytes(&reply));
                                        sent_shm = send_renderer_event_with_fds(
                                            &writer,
                                            tab_number,
                                            &RendererEvent::Compositor { bytes },
                                            &[shm.fd()],
                                        );
                                    }
                                    if !sent_shm {
                                        let reply = match result {
                                            Ok(aries_compositor::TileBuffer { width, height, pixels: aries_compositor::TilePixels::Bgra(pixels) }) => {
                                                aries_compositor::protocol::FromRenderer::TileReady {
                                                    request,
                                                    width,
                                                    height,
                                                    pixels: aries_ipc::Bytes(pixels),
                                                }
                                            }
                                            Err(aries_compositor::RasterError::Stale) => {
                                                aries_compositor::protocol::FromRenderer::TileFailed { request, stale: true }
                                            }
                                            _ => aries_compositor::protocol::FromRenderer::TileFailed { request, stale: false },
                                        };
                                        let bytes = aries_ipc::Bytes(aries_ipc::Wire::to_bytes(&reply));
                                        let _ = send_renderer_event(&writer, tab_number, &RendererEvent::Compositor { bytes });
                                    }
                                });
                            }
                            // Cancels and commit receipts need no work here: a canceled
                            // tile's answer is ignored by the browser.
                            Ok(_) => {}
                            Err(error) => eprintln!("aries: bad compositor message from the browser: {error}"),
                        }
                    }
                    RendererRequest::Inspector { session, action, .. }
                        if !session.is_empty() && session.len() <= aries_process::renderer::MAX_INSPECTOR_SESSION =>
                    {
                        if action == aries_process::renderer::INSPECTOR_ATTACH {
                            let outgoing = Arc::clone(&writer);
                            let name = session.clone();
                            let sink: crate::host_inspector::Sink = Arc::new(move |text| {
                                send_inspector_message(&outgoing, tab_number, &name, text);
                            });
                            let (reply, answer) = oneshot::channel();
                            let failed = Arc::clone(&sink);
                            let _ = commands.send(TabCommand::Inspector(crate::host_inspector::InspectorCommand::Attach {
                                session,
                                sink,
                                reply,
                            }));
                            tokio::task::spawn_local(async move {
                                if !matches!(answer.await, Ok(Ok(()))) {
                                    failed(r#"{"method":"Inspector.detached","params":{"reason":"target_closed"}}"#.to_owned());
                                }
                            });
                        } else if action == aries_process::renderer::INSPECTOR_DETACH {
                            let _ = commands.send(TabCommand::Inspector(crate::host_inspector::InspectorCommand::Detach {
                                session,
                            }));
                        }
                    }
                    RendererRequest::DomDebugger { id, json } => {
                        let (reply, answer) = oneshot::channel();
                        let _ = commands.send(TabCommand::DomDebugger { json, reply });
                        let writer = writer.clone();
                        tokio::task::spawn_local(async move {
                            let (ok, text) = match answer.await {
                                Ok(Ok(value)) => (true, value.to_string()),
                                Ok(Err(message)) => (false, message),
                                Err(_) => (false, "the page closed".to_owned()),
                            };
                            let _ = send_renderer_event(&writer, tab_number, &RendererEvent::EvalResult { id, ok, text });
                        });
                    }
                    RendererRequest::Emulation { json } => {
                        if json.len() <= aries_process::renderer::MAX_EMULATION_JSON {
                            let (reply, answer) = oneshot::channel();
                            let _ = commands.send(TabCommand::Emulation { json, reply });
                            tokio::task::spawn_local(async move {
                                if let Ok(Err(error)) = answer.await {
                                    eprintln!("aries: DevTools emulation failed: {error}");
                                }
                            });
                        }
                    }
                    // A DevTools message with a bad session name, or one that reached the tab queue.
                    RendererRequest::Inspector { .. } => {}
                    RendererRequest::SiteStorageList { .. }
                    | RendererRequest::SiteStorageClear { .. }
                    | RendererRequest::DeviceChosen { .. } => {}
                    // Handled by the process loop.
                    RendererRequest::FullscreenDone { .. } | RendererRequest::FullscreenExited => {}
                }
            }
            Ok(()) = state_rx.changed() => {
                let tab = state_rx.borrow_and_update().clone();
                let document = tab.document.map_or(0, |document| documents.id(document));
                let next = StateWire {
                    url: tab.navigation.as_ref().map(|navigation| navigation.url.to_string()),
                    title: tab.navigation.as_ref().map(|navigation| navigation.title.clone()).unwrap_or_default(),
                    can_go_back: tab.navigation.as_ref().is_some_and(|navigation| navigation.can_go_back),
                    can_go_forward: tab.navigation.as_ref().is_some_and(|navigation| navigation.can_go_forward),
                    loading: tab.loading,
                    pending_url: tab.pending_url.clone(),
                    error: tab.error.clone(),
                    document,
                    editor: tab.editor.as_ref().map(editor_wire),
                    editor_ack: tab.editor_ack,
                };
                if last_state.as_ref() != Some(&next) {
                    if !send(&RendererEvent::State(next.clone())) {
                        break;
                    }
                    last_state = Some(next);
                }
                // The icon travels as a few KiB of pixels, only when it changes.
                let same = match (&last_icon, &tab.favicon) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                };
                if !same {
                    let icon = tab.favicon.as_deref().and_then(favicon_wire);
                    let _ = send(&RendererEvent::Favicon { icon });
                    last_icon = tab.favicon.clone();
                }
            }
            Ok(()) = frame_changes.changed() => {
                // The engine painted straight into a shared slot: lend that slot
                // to the browser (no pixels are copied) and keep it unpainted
                // until the browser releases it.
                let meta = viewport.read(|frame| {
                    frame.pixels.map(|_| (
                        frame.document,
                        frame.sequence,
                        frame.viewport_revision,
                        frame.band_versions.to_vec(),
                        frame.scroll_offset,
                        frame.scroll_range,
                    ))
                }).flatten();
                if let Some((frame_document, sequence, viewport_revision, band_versions, scroll_offset, scroll_range)) = meta
                    && let Some((id, leased_sequence, lease)) = viewport.lease_external()
                    && leased_sequence == sequence
                    && last_sent != Some((id, viewport_revision, sequence))
                {
                    let (set, slot) = aries_process::renderer::split_slot_id(id);
                    let document = documents.id(frame_document);
                    lent.borrow_mut().insert(id, lease);
                    last_sent = Some((id, viewport_revision, sequence));
                    aries_trace::timeline::instant(
                        "devtools.timeline",
                        "DrawFrame",
                        &format!("{{\"sequence\":{sequence},\"viewportRevision\":{viewport_revision}}}"),
                    );
                    let sent = send(&RendererEvent::Frame {
                        set,
                        slot,
                        sequence,
                        viewport_revision,
                        document,
                        scroll_offset,
                        scroll_range,
                        band_versions,
                    });
                    if !sent {
                        break;
                    }
                }
                // Compositor frames: send the layer tree when it changed and the
                // animation set when it changed; tiles are asked for later.
                if let Some(commit) = viewport.read(|frame| frame.compositor.cloned()).flatten() {
                    compositor_store = Some(Arc::clone(&commit.store));
                    let document = documents.id(commit.document);
                    if last_commit != Some((document, commit.tree.epoch)) {
                        last_commit = Some((document, commit.tree.epoch));
                        aries_trace::timeline::instant("devtools.timeline", "Commit", "");
                        let message = aries_compositor::protocol::FromRenderer::Commit {
                            document,
                            viewport_revision: commit.viewport_revision,
                            tree: (*commit.tree).clone(),
                        };
                        let bytes = aries_ipc::Bytes(aries_ipc::Wire::to_bytes(&message));
                        if !send(&RendererEvent::Compositor { bytes }) {
                            break;
                        }
                    }
                    if !last_animations.as_ref().is_some_and(|last| Arc::ptr_eq(last, &commit.animations)) {
                        last_animations = Some(Arc::clone(&commit.animations));
                        let message = aries_compositor::protocol::FromRenderer::Animation(
                            aries_compositor::AnimationCommand::Sync(commit.animations.to_vec()),
                        );
                        let bytes = aries_ipc::Bytes(aries_ipc::Wire::to_bytes(&message));
                        let _ = send(&RendererEvent::Compositor { bytes });
                    }
                }
                let cursor = viewport.cursor();
                let cursor_key = cursor.map(|cursor| (cursor.kind as u8, cursor.document, cursor.viewport_revision));
                if cursor_key != last_cursor {
                    last_cursor = cursor_key;
                    let event = match cursor {
                        Some(cursor) => RendererEvent::Cursor {
                            kind: Some(cursor.kind as u8),
                            document: documents.id(cursor.document),
                            viewport_revision: cursor.viewport_revision,
                        },
                        None => RendererEvent::Cursor { kind: None, document: 0, viewport_revision: 0 },
                    };
                    let _ = send(&event);
                }
                let request = viewport.display_tick_request();
                if request != last_tick {
                    last_tick = request;
                    let _ = send(&RendererEvent::TickRequest { request });
                }
            }
        }
    }
}

/// How an answer from the renderer is handed back.
enum RemoteReply {
    Value(oneshot::Sender<Result<serde_json::Value, String>>),
    Copy(oneshot::Sender<Option<String>>),
    Inspect(oneshot::Sender<ContextTarget>),
    Capture(oneshot::Sender<Result<Vec<u8>, String>>),
    Print(oneshot::Sender<Result<crate::print::PrintOutput, String>>),
}

/// An event of a renderer process: its generation, the event, and for
/// `Frame` the slot it lends.
type RemoteEvent = (
    u64,
    aries_process::renderer::RendererEvent,
    Option<aries_process::renderer::LentFrame>,
);

/// A frame slot lent by a renderer, shown by the window without copying.
/// Dropping it (when the window shows a newer frame) gives the slot back.
struct LentSlot {
    frame: aries_process::renderer::LentFrame,
    process: std::sync::Weak<aries_process::renderer::RendererProcess>,
}

impl aries_core::page::ExternalPixelStorage for LentSlot {
    fn id(&self) -> u64 {
        aries_process::renderer::slot_id(self.frame.set, self.frame.slot)
    }
    fn bytes(&self) -> &[u8] {
        self.frame.buffer.as_slice()
    }
    fn bytes_mut(&mut self) -> Option<&mut [u8]> {
        None
    }
}

impl Drop for LentSlot {
    fn drop(&mut self) {
        if let Some(process) = self.process.upgrade() {
            let _ = process.send(aries_process::renderer::PROCESS_TAB, &aries_process::renderer::RendererRequest::ReleaseFrame {
                set: self.frame.set,
                slot: self.frame.slot,
            });
        }
    }
}

/// Older settings files say `process_per_site: false` only because that was the
/// default then. Once per profile folder, move them to the new default (on);
/// a person who turns it off afterwards keeps it off.
fn migrate_process_default() {
    let marker = crate::settings::config_dir().join(".process-per-site-default-v1");
    if marker.exists() {
        return;
    }
    if !crate::settings::get().process_per_site {
        crate::settings::update(|settings| settings.process_per_site = true);
    }
    if let Err(error) = fs::write(&marker, b"1") {
        eprintln!("aries: could not write {}: {error}", marker.display());
    }
}

/// The site key of an address for renderer processes. The built-in pages the
/// browser serves from its loopback server (`aries://settings/` and the others)
/// form one site of their own, so no web page shares their process.
fn remote_site(url: &url::Url) -> String {
    if crate::internal_pages::global().is_some_and(|pages| pages.owns_url(url.as_str())) {
        return "aries://internal".to_owned();
    }
    aries_process::site::site_key(url)
}

/// Whether a page that moved to `address` by itself has to leave the process
/// of `current_site`. `about:blank` and `about:srcdoc` inherit the page that holds
/// them, so they never move a page (a popup written to with `document.write`
/// needs its opener's process); a `javascript:` address runs where it is.
fn moves_to_other_process(current_site: Option<&str>, address: &str) -> bool {
    let Ok(url) = url::Url::parse(address) else { return false };
    if url.scheme() == "about" || aries_process::site::runs_in_current_page(&url) {
        return false;
    }
    current_site.is_some_and(|current| current != remote_site(&url))
}

/// The process side of one tab: starts, replaces and talks to its renderer.
/// Events from the current process arrive on `sink` tagged with a generation;
/// events from an older process are ignored by the receiver.
pub struct RemoteTab {
    profile: Option<PathBuf>,
    /// The current renderer process and this tab's number in it.
    process: std::sync::Mutex<Option<(Arc<aries_process::renderer::RendererProcess>, u32)>>,
    /// A new process for a cross-site navigation that has not committed yet.
    /// The old page stays on screen, and keeps answering, until the new one
    /// reports its first document (`commit_pending`); the old process is
    /// closed then, not when the navigation starts.
    pending: std::sync::Mutex<Option<PendingProcess>>,
    /// The newest process generation handed out (the pending one, when there is one).
    generation: Arc<std::sync::atomic::AtomicU64>,
    /// The generation of the process whose page is shown.
    shown: std::sync::atomic::AtomicU64,
    sink: mpsc::UnboundedSender<RemoteEvent>,
    /// Last window geometry and activity, replayed to a new process.
    remembered: std::sync::Mutex<(Option<aries_process::renderer::RendererRequest>, Option<aries_process::renderer::RendererRequest>)>,
    /// A popup with a live `window.opener` that has no window link in the
    /// router: it stays in its opener's process when the page moves to another
    /// site, so the native opener link keeps working. A popup with a link
    /// (`remote_window::local_link_of`) moves instead and keeps its opener
    /// through a stand-in; `window_moved!` clears this flag when it does.
    keeps_opener: std::sync::atomic::AtomicBool,
    /// W20: the window link to an opener in another process. Every renderer
    /// this tab starts gets it, so `window.opener` survives process changes.
    opener_link: std::sync::Mutex<Option<String>>,
    /// The tab's key in the window-link router (0 until `run_remote_tab` sets it).
    router_key: std::sync::atomic::AtomicU64,
}

struct PendingProcess {
    process: Arc<aries_process::renderer::RendererProcess>,
    tab: u32,
    generation: u64,
    started: Instant,
}

/// Every live renderer process, for the cookie relay.
static RENDERERS: std::sync::Mutex<Vec<std::sync::Weak<aries_process::renderer::RendererProcess>>> =
    std::sync::Mutex::new(Vec::new());

fn register_renderer(process: &Arc<aries_process::renderer::RendererProcess>) {
    if let Ok(mut all) = RENDERERS.lock() {
        all.retain(|known| known.strong_count() > 0);
        all.push(Arc::downgrade(process));
    }
}

/// Sends one cookie change to every renderer except the one that made it
/// (`origin`), from a thread of its own (a send can wait on a slow renderer).
type EngineJob = Box<dyn FnOnce(&Browser) + Send>;

/// The page engine of this process, reached from other threads.
static ENGINE_JOBS: std::sync::OnceLock<mpsc::UnboundedSender<EngineJob>> = std::sync::OnceLock::new();

/// Runs `job` with this process's page engine on the host thread. The answer
/// is an error when the process runs no engine of its own (every page in a
/// renderer process) or the host stopped. Await it, or use `blocking_recv`
/// off the async runtime.
pub fn with_engine<R: Send + 'static>(
    job: impl FnOnce(&Browser) -> R + Send + 'static,
) -> oneshot::Receiver<R> {
    let (reply, answer) = oneshot::channel();
    if let Some(jobs) = ENGINE_JOBS.get() {
        let _ = jobs.send(Box::new(move |browser: &Browser| {
            let _ = reply.send(job(browser));
        }));
    }
    answer
}

/// Like [`with_engine`], waiting on this thread for at most `timeout`. For
/// page-command threads (never the window or host thread). `None`: no engine
/// in this process, or no answer in time.
pub fn with_engine_blocking<R: Send + 'static>(
    timeout: Duration,
    job: impl FnOnce(&Browser) -> R + Send + 'static,
) -> Option<R> {
    let jobs = ENGINE_JOBS.get()?;
    let (reply, answer) = std::sync::mpsc::channel();
    jobs.send(Box::new(move |browser: &Browser| {
        let _ = reply.send(job(browser));
    }))
    .ok()?;
    answer.recv_timeout(timeout).ok()
}

type SiteStorageWaiters = std::sync::Mutex<std::collections::HashMap<u64, std::sync::mpsc::Sender<Vec<String>>>>;

fn site_storage_waiters() -> &'static SiteStorageWaiters {
    static WAITERS: std::sync::OnceLock<SiteStorageWaiters> = std::sync::OnceLock::new();
    WAITERS.get_or_init(Default::default)
}

/// A renderer answered a site storage request.
fn deliver_site_storage(id: u64, origins: Vec<String>) {
    let waiter = site_storage_waiters()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&id);
    if let Some(waiter) = waiter {
        let _ = waiter.send(origins);
    }
}

/// Asks every live renderer process for the origins it keeps site storage
/// for (`clear: None`), or tells each to delete the storage of these origins.
/// Blocks for at most 3 s; call it off the window and host threads. Renderer
/// processes keep site storage in memory, so this reaches what open tabs hold.
pub fn renderer_site_storage(clear: Option<&[String]>) -> Vec<String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let targets: Vec<Arc<aries_process::renderer::RendererProcess>> = RENDERERS
        .lock()
        .map(|all| all.iter().filter_map(std::sync::Weak::upgrade).collect())
        .unwrap_or_default();
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut ids = Vec::new();
    for process in targets.iter().filter(|process| process.is_alive()) {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        site_storage_waiters()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, sender.clone());
        let request = match clear {
            Some(origins) => aries_process::renderer::RendererRequest::SiteStorageClear { id, origins: origins.to_vec() },
            None => aries_process::renderer::RendererRequest::SiteStorageList { id },
        };
        if process.send(aries_process::renderer::PROCESS_TAB, &request).is_ok() {
            ids.push(id);
        } else {
            site_storage_waiters().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&id);
        }
    }
    drop(sender);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut origins = Vec::new();
    for _ in 0..ids.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(left) {
            Ok(found) => origins.extend(found),
            Err(_) => break,
        }
    }
    let mut waiters = site_storage_waiters().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for id in ids {
        waiters.remove(&id);
    }
    drop(waiters);
    origins.sort();
    origins.dedup();
    origins
}

fn relay_cookie_change(origin: Option<&Arc<aries_process::renderer::RendererProcess>>, bytes: Vec<u8>) {
    static RELAY: std::sync::OnceLock<
        Option<std::sync::mpsc::Sender<(Option<std::sync::Weak<aries_process::renderer::RendererProcess>>, Vec<u8>)>>,
    > = std::sync::OnceLock::new();
    let relay = RELAY.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<(Option<std::sync::Weak<aries_process::renderer::RendererProcess>>, Vec<u8>)>();
        thread::Builder::new()
            .name("aries-cookie-relay".into())
            .spawn(move || {
                for (origin, bytes) in receiver {
                    let targets: Vec<_> = RENDERERS
                        .lock()
                        .map(|all| all.iter().filter_map(std::sync::Weak::upgrade).collect())
                        .unwrap_or_default();
                    for process in targets {
                        let is_origin = origin.as_ref().is_some_and(|origin| std::ptr::eq(origin.as_ptr(), Arc::as_ptr(&process)));
                        if !is_origin && process.is_alive() {
                            let _ = process.send(
                                aries_process::renderer::PROCESS_TAB,
                                &aries_process::renderer::RendererRequest::CookieChange { bytes: aries_ipc::Bytes(bytes.clone()) },
                            );
                        }
                    }
                }
            })
            .ok()
            .map(|_| sender)
    });
    if let Some(relay) = relay {
        let _ = relay.send((origin.map(Arc::downgrade), bytes));
    }
}

/// What `RemoteTab::attach_popup` needs: the opener's process and the popup's tab number.
pub struct RemotePopup {
    pub process: Arc<aries_process::renderer::RendererProcess>,
    pub tab: u32,
    /// The opener tab's router key (set by the browser, never read from the renderer).
    pub opener_key: u64,
    /// The link id the opener's page chose (an unnamed popup), if any.
    pub link: Option<String>,
    /// The popup's window name, empty when unnamed.
    pub name: String,
}

impl RemoteTab {
    /// True when new tabs should run in renderer processes. On by default:
    /// the `process_per_site` setting decides (it defaults to on),
    /// `ARIES_PROCESS_PER_SITE=0` turns it off and `=1` on, never with
    /// `ARIES_NO_PROCESSES=1`, never inside a renderer, Linux only. After
    /// repeated renderer start failures (`flags::renderers_given_up`) it
    /// stays off for the rest of the run, so new tabs run in this process.
    pub fn wanted() -> bool {
        if std::env::args().any(|argument| argument == "--aries-helper=renderer") {
            return false;
        }
        if !cfg!(target_os = "linux") || aries_process::flags::killed() || aries_process::flags::renderers_given_up() {
            return false;
        }
        // Unit tests of the in-process host stay in process unless a test asks for renderers.
        if cfg!(test) && !aries_process::flags::process_per_site_forced() {
            return false;
        }
        // The environment decides when it is set (`ARIES_PROCESS_PER_SITE=0` is the opt-out).
        if aries_process::flags::process_per_site_forced() {
            return aries_process::flags::process_per_site();
        }
        migrate_process_default();
        crate::settings::get().process_per_site
    }

    pub fn new(profile: Option<PathBuf>, sink: mpsc::UnboundedSender<RemoteEvent>) -> Self {
        Self {
            profile,
            process: std::sync::Mutex::new(None),
            pending: std::sync::Mutex::new(None),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            shown: std::sync::atomic::AtomicU64::new(0),
            sink,
            remembered: std::sync::Mutex::new((None, None)),
            keeps_opener: std::sync::atomic::AtomicBool::new(false),
            opener_link: std::sync::Mutex::new(None),
            router_key: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Tells the tab which router key its windows are filed under, so a new
    /// renderer process can be told the windows this tab opened.
    pub fn set_router_key(&self, key: u64) {
        self.router_key.store(key, std::sync::atomic::Ordering::SeqCst);
    }

    fn listener(&self, generation: u64) -> aries_process::renderer::EventListener {
        let sink = self.sink.clone();
        Box::new(
            move |event: &aries_process::renderer::RendererEvent,
                  lent: Option<aries_process::renderer::LentFrame>| {
                let _ = sink.send((generation, event.clone(), lent));
            },
        )
    }

    /// Takes over a popup tab that lives in its opener's process.
    pub fn attach_popup(&self, popup: RemotePopup) {
        use std::sync::atomic::Ordering;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        popup.process.attach(popup.tab, self.listener(generation));
        self.shown.store(generation, Ordering::SeqCst);
        self.keeps_opener.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = self.process.lock() {
            *slot = Some((popup.process, popup.tab));
        }
    }

    /// Whether a page-initiated move to another site should stay in this process.
    pub fn keeps_opener(&self) -> bool {
        self.keeps_opener.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// An address the person typed: the opener link ends, normal isolation applies.
    pub fn set_opener_link(&self, link: Option<String>) {
        if let Ok(mut slot) = self.opener_link.lock() {
            *slot = link;
        }
    }

    pub fn opener_link(&self) -> Option<String> {
        self.opener_link.lock().ok()?.clone()
    }

    pub fn forget_opener(&self) {
        self.keeps_opener.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Number of the process whose page is shown. Events tagged with another
    /// number are stale, except those of the pending process (`pending_generation`).
    pub fn generation(&self) -> u64 {
        self.shown.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Number of the process a cross-site navigation is loading in, if any.
    pub fn pending_generation(&self) -> Option<u64> {
        self.pending.lock().ok()?.as_ref().map(|pending| pending.generation)
    }

    /// True while a new process loads a page that has not committed.
    pub fn has_pending(&self) -> bool {
        self.pending_generation().is_some()
    }

    /// How long the pending process has been loading.
    pub fn pending_age(&self) -> Option<Duration> {
        self.pending.lock().ok()?.as_ref().map(|pending| pending.started.elapsed())
    }

    /// The process with this generation (shown or pending), if it is still ours.
    pub fn process_of(&self, generation: u64) -> Option<Arc<aries_process::renderer::RendererProcess>> {
        if generation == self.generation() {
            return self.current_process();
        }
        let pending = self.pending.lock().ok()?;
        pending.as_ref().filter(|pending| pending.generation == generation).map(|pending| pending.process.clone())
    }

    /// The pending process takes over: its page is the tab's page from now on
    /// and the old process is closed. Returns false when nothing was pending.
    pub fn commit_pending(&self) -> bool {
        let Some(pending) = self.pending.lock().ok().and_then(|mut slot| slot.take()) else { return false };
        let old = match self.process.lock() {
            Ok(mut slot) => slot.replace((pending.process, pending.tab)),
            Err(_) => None,
        };
        self.shown.store(pending.generation, std::sync::atomic::Ordering::SeqCst);
        if let Some((old, tab)) = old {
            old.detach(tab);
        }
        true
    }

    /// Gives up the pending process (the person pressed Stop, started another
    /// navigation or the process died). The shown page stays.
    pub fn drop_pending(&self) {
        if let Some(pending) = self.pending.lock().ok().and_then(|mut slot| slot.take()) {
            pending.process.detach(pending.tab);
        }
    }

    /// Site key of the current process.
    pub fn site(&self) -> Option<String> {
        self.process.lock().ok()?.as_ref().map(|(process, _)| process.site().to_owned())
    }

    /// Opens `target` in the renderer for its site, starting a new process when
    /// there is none or the site differs. Returns true when a new process started.
    pub fn navigate(&self, target: &str) -> Result<bool> {
        let url = url::Url::parse(target).context("parse the address")?;
        if aries_process::site::runs_in_current_page(&url) {
            // `javascript:` runs in the page that is showing, in its own process.
            let current = self.process.lock().ok().and_then(|slot| slot.clone());
            return match current {
                Some((process, tab)) if process.is_alive() => {
                    process
                        .send(tab, &aries_process::renderer::RendererRequest::Navigate { url: Some(target.to_owned()) })
                        .map_err(|error| anyhow::anyhow!("renderer is gone: {error}"))?;
                    Ok(false)
                }
                _ => Err(anyhow::anyhow!("there is no page to run the script in")),
            };
        }
        let site = remote_site(&url);
        let request = aries_process::renderer::RendererRequest::Navigate { url: Some(target.to_owned()) };
        let gone = |error: aries_ipc::IpcError| anyhow::anyhow!("renderer is gone: {error}");
        // The shown process belongs to this site: the page loads there.
        let shown = self.process.lock().ok().and_then(|slot| slot.clone());
        if let Some((process, tab)) = shown.as_ref()
            && process.site() == site
            && process.is_alive()
        {
            self.drop_pending();
            process.send(*tab, &request).map_err(gone)?;
            return Ok(false);
        }
        // A process for this site is already loading it.
        let loading = self
            .pending
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|pending| (pending.process.clone(), pending.tab)));
        if let Some((process, tab)) = loading
            && process.site() == site
            && process.is_alive()
        {
            process.send(tab, &request).map_err(gone)?;
            return Ok(true);
        }
        let (process, generation) = self.start_process(&site)?;
        process.send(aries_process::renderer::FIRST_TAB, &request).map_err(gone)?;
        let shown_alive = shown.as_ref().is_some_and(|(process, _)| process.is_alive());
        if shown_alive {
            // Keep the old page until the new one commits.
            let replaced = self.pending.lock().ok().and_then(|mut slot| {
                slot.replace(PendingProcess {
                    process,
                    tab: aries_process::renderer::FIRST_TAB,
                    generation,
                    started: Instant::now(),
                })
            });
            if let Some(replaced) = replaced {
                replaced.process.detach(replaced.tab);
            }
        } else {
            // No page on screen to keep (first page, or it crashed).
            self.drop_pending();
            let old = self
                .process
                .lock()
                .ok()
                .and_then(|mut slot| slot.replace((process, aries_process::renderer::FIRST_TAB)));
            if let Some((old, tab)) = old {
                old.detach(tab);
            }
            self.shown.store(generation, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(true)
    }

    /// The current renderer process and this tab's number in it.
    pub fn current(&self) -> Option<(Arc<aries_process::renderer::RendererProcess>, u32)> {
        self.process.lock().ok()?.clone()
    }

    /// Sends any other request to the current renderer (no-op without one).
    /// Viewport and activity requests are remembered for the next process.
    pub fn send(&self, request: aries_process::renderer::RendererRequest) -> Result<()> {
        use aries_process::renderer::RendererRequest as Request;
        if let Ok(mut remembered) = self.remembered.lock() {
            match &request {
                Request::Viewport { .. } => remembered.0 = Some(request.clone()),
                Request::Activity { .. } => remembered.1 = Some(request.clone()),
                _ => {}
            }
        }
        let process = self.process.lock().ok().and_then(|slot| slot.clone());
        match process {
            Some((process, tab)) => process
                .send(tab, &request)
                .map_err(|error| anyhow::anyhow!("renderer is gone: {error}")),
            None => Ok(()),
        }
    }

    /// The current renderer process, if any.
    pub fn current_process(&self) -> Option<Arc<aries_process::renderer::RendererProcess>> {
        self.process.lock().ok()?.as_ref().map(|(process, _)| process.clone())
    }

    /// Leaves the current renderer process. The process ends when no other tab
    /// (a popup sharing it) is attached.
    pub fn close(&self) {
        self.drop_pending();
        self.close_shown();
    }

    /// Leaves the shown process only (a process loading the next page stays).
    pub fn close_shown(&self) {
        if let Ok(mut slot) = self.process.lock()
            && let Some((process, tab)) = slot.take()
        {
            process.detach(tab);
        }
    }

    /// Starts a renderer process for `site` for this tab and tells it what it needs
    /// to know: the cookies, the window's color scheme, the window geometry and
    /// whether the tab is shown. Returns it with its generation number.
    fn start_process(&self, site: &str) -> Result<(Arc<aries_process::renderer::RendererProcess>, u64)> {
        use aries_process::renderer::{PROCESS_TAB, RendererProcess, RendererRequest};
        use std::sync::atomic::Ordering;

        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let mut extra: Vec<String> = self
            .opener_link()
            .map(|link| vec![format!("--opener-link={link}")])
            .unwrap_or_default();
        // Windows this tab opened stay reachable by name from its next page
        // (they are in other processes from now on).
        let router_key = self.router_key.load(Ordering::SeqCst);
        if router_key != 0 {
            let named = crate::remote_window::named_windows(router_key);
            if !named.is_empty() {
                extra.push(format!("--named-windows={}", crate::remote_window::encode_named_windows(&named)));
            }
        }
        let process = match RendererProcess::spawn_with_args(site, self.profile.as_deref(), &extra, self.listener(generation)) {
            Ok(process) => process,
            Err(error) => {
                if aries_process::flags::note_renderer_failure() {
                    eprintln!("aries: renderer processes keep failing; new tabs run in the browser process");
                }
                return Err(anyhow::Error::new(error).context("start the renderer process"));
            }
        };
        register_renderer(&process);
        // One cookie jar for every tab: the new process starts with the hub's cookies.
        if let Some(bytes) = aries_core::cookie_hub::snapshot_bytes()
            && bytes.len() <= aries_process::renderer::MAX_COOKIE_SNAPSHOT
        {
            let _ = process.send(PROCESS_TAB, &RendererRequest::CookieSnapshot { bytes: aries_ipc::Bytes(bytes) });
        }
        let scheme = COLOR_SCHEME.load(Ordering::SeqCst);
        if scheme != 0 {
            let _ = process.send(aries_process::renderer::FIRST_TAB, &RendererRequest::ColorScheme { scheme });
        }
        let overrides = PERMISSION_OVERRIDES.lock().map(|known| known.clone()).unwrap_or_default();
        if !overrides.is_empty() {
            let entries = overrides
                .into_iter()
                .map(|(origin, permission, setting)| (origin, (permission, setting)))
                .collect();
            let _ = process.send(aries_process::renderer::FIRST_TAB, &RendererRequest::PermissionOverrides { entries });
        }
        // Tell the new renderer how big the window is and whether it is shown.
        if let Ok(remembered) = self.remembered.lock() {
            for request in [&remembered.0, &remembered.1].into_iter().flatten() {
                let _ = process.send(aries_process::renderer::FIRST_TAB, request);
            }
        }
        Ok((process, generation))
    }
}

/// The value inside a protocol result such as `{"result":{"value":...}}`.
fn probe_value(value: &serde_json::Value) -> &serde_json::Value {
    value
        .pointer("/result/value")
        .or_else(|| value.get("value"))
        .unwrap_or(value)
}

/// Reads scroll position and the values of form fields (not passwords, files or
/// hidden fields) of the page, as JSON text. Run in a page that is about to be left.
const PAGE_STATE_SCRIPT: &str = "(()=>{try{const f=[];document.querySelectorAll('input,textarea,select').forEach((e,i)=>{\
const t=(e.type||'').toLowerCase();if(t==='password'||t==='hidden'||t==='file'||f.length>=200)return;\
const c=t==='checkbox'||t==='radio';f.push({i,k:e.tagName+':'+t,n:e.name||e.id||'',v:c?e.checked:String(e.value||'').slice(0,10000)});});\
return JSON.stringify({x:scrollX,y:scrollY,f});}catch(_){return '';}})()";

/// Puts saved scroll position and form values back (the argument is the JSON
/// text `PAGE_STATE_SCRIPT` made, passed as a string literal).
fn restore_page_script(saved: &str) -> String {
    let literal = serde_json::to_string(saved).unwrap_or_else(|_| "\"\"".to_owned());
    format!(
        "((text)=>{{try{{const s=JSON.parse(text);const els=document.querySelectorAll('input,textarea,select');\
for(const f of s.f||[]){{const e=els[f.i];if(!e||e.tagName+':'+(e.type||'').toLowerCase()!==f.k||(e.name||e.id||'')!==f.n)continue;\
if(typeof f.v==='boolean'){{e.checked=f.v;}}else{{e.value=f.v;}}\
e.dispatchEvent(new Event('input',{{bubbles:true}}));e.dispatchEvent(new Event('change',{{bubbles:true}}));}}\
scrollTo(s.x||0,s.y||0);}}catch(_){{}}}})({literal})"
    )
}

/// The saved states of the last pages a tab left across a process change, by address.
type SavedPages = Vec<(String, String)>;
const MAX_SAVED_PAGES: usize = 32;

fn remember_page_state(saved: &mut SavedPages, url: String, text: &str) {
    if text.is_empty() || text.len() > 4 * 1024 * 1024 {
        return;
    }
    saved.retain(|(known, _)| *known != url);
    saved.push((url, text.to_owned()));
    if saved.len() > MAX_SAVED_PAGES {
        saved.remove(0);
    }
}

/// The viewer address (loopback page) for a link to a PDF, when the PDF viewer page exists.
fn pdf_redirect(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let viewer = crate::address_target::pdf_viewer_url(&url)?;
    let resolved = crate::internal_pages::resolve(&viewer);
    // Not resolved: the page server is not running, show the PDF as it is.
    (!resolved.starts_with("aries://")).then_some(resolved)
}

/// Ends a waiting evaluation with a failure.
fn fail_reply(reply: RemoteReply, reason: &str) {
    match reply {
        RemoteReply::Value(reply) => {
            let _ = reply.send(Err(reason.to_owned()));
        }
        RemoteReply::Copy(reply) => {
            let _ = reply.send(None);
        }
        RemoteReply::Inspect(reply) => {
            let _ = reply.send(ContextTarget::default());
        }
        RemoteReply::Capture(reply) => {
            let _ = reply.send(Err(reason.to_owned()));
        }
        RemoteReply::Print(reply) => {
            let _ = reply.send(Err(reason.to_owned()));
        }
    }
}

/// The window-facing half of a remote tab (see the section comment).
async fn run_remote_tab(
    downloads: Rc<Downloads>,
    events: EventSink,
    mut tab: OpenTab,
) {
    use aries_process::renderer::{
        DropFileWire, RendererEvent, RendererRequest as Request, StateWire, SurfaceWire,
    };

    let remote_key = tab.remote_key.unwrap_or_default();
    let (sink, mut incoming) = mpsc::unbounded_channel();
    let opened = std::mem::replace(&mut tab.page, TabPage::Remote(None));
    let remote = match opened {
        TabPage::RemotePopup(profile, popup) => {
            let remote = RemoteTab::new(profile, sink);
            // The popup starts next to its opener: file a local window link for
            // it, so a later move to another process swaps the object behind the
            // opener's window instead of leaving the popup where it is.
            crate::remote_window::register_local_popup(
                popup.opener_key,
                remote_key,
                popup.link.as_deref(),
                &popup.name,
            );
            remote.attach_popup(popup);
            remote
        }
        TabPage::Remote(profile) => RemoteTab::new(profile, sink),
        TabPage::RemoteOpener(profile, url, link) => {
            // W20: a cross-site popup whose opener is in another process. Its
            // renderer gets the link so `window.opener` is a stand-in.
            let remote = RemoteTab::new(profile, sink);
            remote.set_opener_link(Some(link));
            if remote.navigate(&url).is_err() {
                tab.state.send_modify(|state| state.error = Some("The popup could not open".to_owned()));
            }
            remote
        }
        _ => RemoteTab::new(None, sink),
    };
    remote.set_router_key(remote_key);
    // W20: this tab's end of cross-process window links.
    let (router_tx, mut router_rx) = mpsc::unbounded_channel::<crate::remote_window::ToTab>();
    crate::remote_window::register_tab(remote_key, router_tx, remote.opener_link().as_deref());
    let mut routed_site: Option<String> = None;
    let staging = renderer_staging_root();
    let mut waiting: std::collections::HashMap<u64, RemoteReply> = std::collections::HashMap::new();
    let mut next_id = 1u64;
    let mut surface: Option<(ViewportSurface, u64)> = None;
    let mut activity = DocumentActivity::new(false, false);
    // Sessions that crossed a process boundary: the renderer only knows its own history.
    let mut back: Vec<String> = Vec::new();
    let mut forward: Vec<String> = Vec::new();
    let mut last_url: Option<String> = None;
    let mut page = StateWire::default();
    // Whether the current renderer process has reported a page yet (a process
    // that dies before that counts as a failed start).
    let mut got_state = false;
    // Evaluations waiting for a renderer, with the time they were asked.
    let mut asked: std::collections::HashMap<u64, Instant> = std::collections::HashMap::new();
    // Permission questions from the renderer: asked so far, and answered (a
    // renderer may have a few open at once, not an endless stream).
    let mut permission_prompts = 0usize;
    let permission_done = Rc::new(std::cell::Cell::new(0usize));
    let mut sweep = tokio::time::interval(Duration::from_secs(5));
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Heartbeat: the renderer reports `Pong` from its page loop; no answer for
    // ten seconds marks the page unresponsive. Also times out a pending process.
    let mut heartbeat = tokio::time::interval(Duration::from_secs(2));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_pong = Instant::now();
    // What a navigation to a new process changes in this tab once that process
    // owns the page: (put the old address on the back stack, clear forward).
    let mut moving: Option<(bool, bool)> = None;
    // Scroll and form state of pages left across a process change, and the
    // state to put back into the page being loaded by Back or Forward.
    let saved: Rc<RefCell<SavedPages>> = Rc::default();
    let mut restore: Option<(String, String)> = None;
    // DevTools: commands of open inspector sessions wait here for the renderer
    // (they bypass this loop's command queue, see `host_inspector.rs`).
    let (inspector_tx, mut inspector_rx) = mpsc::unbounded_channel::<(String, String)>();

    // A popup that still shares its opener's process: before it may start a
    // renderer for another site, its next renderers must know the link (so
    // `window.opener` is a stand-in there), unless the page cut the opener.
    macro_rules! prepare_window_move {
        () => {
            if let Some((link, severed)) = crate::remote_window::local_link_of(remote_key)
                && !severed
            {
                remote.set_opener_link(Some(link));
            }
        };
    }
    // After a new renderer process started for this tab: every local window
    // link it is an end of turns remote, and the page that stays behind swaps
    // the window object it holds for a stand-in.
    macro_rules! window_moved {
        () => {
            crate::remote_window::tab_left_process(remote_key);
            // No longer in the opener's process: later moves are ordinary ones.
            remote.forget_opener();
        };
    }

    // The tab starts showing a page of a new process (at once when there was no
    // page to keep, otherwise when the new process commits).
    macro_rules! apply_move {
        ($push:expr, $clear:expr, $clear_frame:expr) => {{
            window_moved!();
            if $push {
                if let Some(previous) = last_url.take() {
                    back.push(previous);
                }
            } else {
                last_url = None;
            }
            if $clear {
                forward.clear();
            }
            if $clear_frame {
                tab.viewport.clear_external();
            }
            tab.state.send_modify(|state| {
                state.favicon = None;
                state.editor = None;
                if state.unresponsive {
                    state.unresponsive = false;
                    if state.error.as_deref() == Some(UNRESPONSIVE_MESSAGE) {
                        state.error = None;
                    }
                }
            });
            // The history flags belong to the old process; the new one reports its own.
            page = StateWire::default();
            got_state = false;
            last_pong = Instant::now();
            // DevTools sessions follow the page into the new process.
            for session in crate::host_inspector::sessions_of(remote_key) {
                let _ = remote.send(Request::Inspector {
                    session: session.clone(),
                    action: aries_process::renderer::INSPECTOR_ATTACH,
                    text: String::new(),
                });
                crate::host_inspector::deliver_from_renderer(
                    remote_key,
                    &session,
                    r#"{"method":"Aries.sessionReset","params":{}}"#.to_owned(),
                );
            }
        }};
    }
    // Saves scroll position and form values of the page that a new process is
    // about to replace (the old process answers until the new one commits).
    macro_rules! save_leaving_page {
        () => {{
            if let Some(url) = last_url.clone() {
                let (reply, answer) = oneshot::channel();
                let id = next_id;
                next_id += 1;
                if remote.send(Request::Evaluate { id, script: PAGE_STATE_SCRIPT.to_owned() }).is_ok() {
                    waiting.insert(id, RemoteReply::Value(reply));
                    asked.insert(id, Instant::now());
                    let saved = saved.clone();
                    tokio::task::spawn_local(async move {
                        if let Ok(Ok(value)) = answer.await
                            && let Some(text) = probe_value(&value).as_str()
                        {
                            remember_page_state(&mut saved.borrow_mut(), url, text);
                        }
                    });
                }
            }
        }};
    }
    // After `remote.navigate` started a process: apply the move now, or when it commits.
    macro_rules! moved_to_new_process {
        ($push:expr, $clear:expr) => {{
            if remote.has_pending() {
                save_leaving_page!();
                moving = Some(($push, $clear));
            } else {
                apply_move!($push, $clear, true);
            }
        }};
    }

    // Compositor: this tab's renderer process rasters its layers' tiles.
    // Raster workers ask through this channel; the loop below forwards.
    let (tile_tx, mut tile_rx) = mpsc::unbounded_channel::<aries_compositor::protocol::ToRenderer>();
    let tile_raster = aries_compositor::protocol::RemoteRaster::new(move |message| tile_tx.send(message).is_ok());
    let mut remote_tree: Option<(u64, u64, Arc<aries_compositor::LayerTree>)> = None;
    let mut remote_animations: Arc<[aries_compositor::AnimationSpec]> = Arc::from([]);
    let send_compositor = |remote: &RemoteTab, message: &aries_compositor::protocol::ToRenderer| {
        let bytes = aries_ipc::Bytes(aries_ipc::Wire::to_bytes(message));
        let _ = remote.send(Request::Compositor { bytes });
    };

    loop {
        tokio::select! {
            Some(message) = tile_rx.recv() => {
                send_compositor(&remote, &message);
            }
            _ = heartbeat.tick() => {
                // A new process that never showed a page in half a minute is given up.
                if remote.pending_age().is_some_and(|age| age > Duration::from_secs(30)) {
                    remote.drop_pending();
                    moving = None;
                    tab.state.send_modify(|state| {
                        state.loading = false;
                        state.pending_url = None;
                        state.error = Some("The page took too long to open.".to_owned());
                    });
                }
                // A page whose scripts never return does not answer the heartbeat.
                let alive = remote.current_process().is_some_and(|process| process.is_alive());
                // A page stopped at a DevTools breakpoint answers nothing, by design.
                if crate::host_inspector::is_paused(remote_key) {
                    last_pong = Instant::now();
                } else if alive && got_state && last_pong.elapsed() > Duration::from_secs(10) {
                    tab.state.send_if_modified(|state| {
                        if state.unresponsive {
                            return false;
                        }
                        state.unresponsive = true;
                        state.error = Some(UNRESPONSIVE_MESSAGE.to_owned());
                        true
                    });
                }
            }
            _ = sweep.tick(), if !asked.is_empty() => {
                // An evaluation the page never answered (a hung page) must not
                // hold DevTools, the AI panel or an extension forever.
                let now = Instant::now();
                let stale: Vec<u64> = asked
                    .iter()
                    .filter(|(_, since)| now.duration_since(**since) > Duration::from_secs(30))
                    .map(|(id, _)| *id)
                    .collect();
                for id in stale {
                    asked.remove(&id);
                    if let Some(reply) = waiting.remove(&id) {
                        fail_reply(reply, "the page did not answer");
                    }
                }
            }
            command = tab.commands.recv() => {
                let Some(command) = command else { break };
                match command {
                    TabCommand::Navigate(Some(target)) => {
                        tab.state.send_modify(|state| {
                            state.loading = true;
                            state.error = None;
                            state.pending_url = Some(target.clone());
                        });
                        // An address from the window starts a fresh browsing
                        // context: a popup's opener link ends here.
                        // (A popup with a window link keeps the link: it moves with the tab.)
                        if crate::remote_window::local_link_of(remote_key).is_none() {
                            remote.forget_opener();
                        }
                        prepare_window_move!();
                        // A PDF link opens in the viewer page.
                        let target = pdf_redirect(&target).unwrap_or(target);
                        match remote.navigate(&target) {
                            Ok(started) => {
                                if started {
                                    moved_to_new_process!(true, true);
                                }
                            }
                            Err(error) => tab.state.send_modify(|state| {
                                state.loading = false;
                                state.pending_url = None;
                                state.error = Some(format!("{error:#}"));
                            }),
                        }
                    }
                    TabCommand::Navigate(None) => {
                        // Reload. A page whose process crashed has no process any
                        // more: start a new one for the same address.
                        let alive = remote.current_process().is_some_and(|process| process.is_alive());
                        if alive {
                            let _ = remote.send(Request::Navigate { url: None });
                        } else if let Some(target) = last_url.clone().or_else(|| page.url.clone()) {
                            tab.state.send_modify(|state| {
                                state.loading = true;
                                state.error = None;
                                state.pending_url = Some(target.clone());
                            });
                            prepare_window_move!();
                            match remote.navigate(&target) {
                                Ok(started) => {
                                    if started {
                                        moved_to_new_process!(false, false);
                                    }
                                }
                                Err(error) => tab.state.send_modify(|state| {
                                    state.loading = false;
                                    state.pending_url = None;
                                    state.error = Some(format!("{error:#}"));
                                }),
                            }
                        }
                    }
                    TabCommand::History(delta) => {
                        tab.state.send_modify(|state| state.error = None);
                        // Inside one process the renderer has the history; across
                        // processes this tab does.
                        let target = if delta < 0 && !page.can_go_back {
                            back.pop().inspect(|_| { if let Some(current) = last_url.clone() { forward.push(current); } })
                        } else if delta > 0 && !page.can_go_forward {
                            forward.pop().inspect(|_| { if let Some(current) = last_url.clone() { back.push(current); } })
                        } else {
                            None
                        };
                        match target {
                            Some(target) => {
                                tab.state.send_modify(|state| {
                                    state.loading = true;
                                    state.pending_url = Some(target.clone());
                                });
                                prepare_window_move!();
                                // The scroll position and form values of that page come back
                                // once it has loaded.
                                restore = saved
                                    .borrow()
                                    .iter()
                                    .find(|(known, _)| *known == target)
                                    .map(|(known, text)| (known.clone(), text.clone()));
                                match remote.navigate(&target) {
                                    Ok(true) => { moved_to_new_process!(false, false); }
                                    Ok(false) => {}
                                    Err(error) => tab.state.send_modify(|state| {
                                        state.loading = false;
                                        state.error = Some(format!("{error:#}"));
                                    }),
                                }
                            }
                            None => { let _ = remote.send(Request::History { delta }); }
                        }
                    }
                    TabCommand::Stop => {
                        // A page still loading in a new process is given up; the shown page stays.
                        remote.drop_pending();
                        moving = None;
                        tab.state.send_modify(|state| {
                            state.loading = false;
                            state.pending_url = None;
                        });
                        let _ = remote.send(Request::Stop);
                    }
                    TabCommand::Viewport { surface: viewport, revision, pointer_position } => {
                        surface = Some((viewport, revision));
                        let _ = remote.send(Request::Viewport {
                            surface: SurfaceWire {
                                inner_width: viewport.inner_width,
                                inner_height: viewport.inner_height,
                                outer_width: viewport.outer_width,
                                outer_height: viewport.outer_height,
                                device_pixel_ratio: viewport.device_pixel_ratio,
                                screen_width: viewport.screen_width,
                                screen_height: viewport.screen_height,
                                screen_avail_width: viewport.screen_avail_width,
                                screen_avail_height: viewport.screen_avail_height,
                                window_x: viewport.window_x,
                                window_y: viewport.window_y,
                            },
                            revision,
                            pointer: pointer_position,
                        });
                    }
                    TabCommand::Activity(next) => {
                        activity = next;
                        if !next.focused {
                            tab.state.send_if_modified(|state| state.editor.take().is_some());
                        }
                        let _ = remote.send(Request::Activity { focused: next.focused, visible: next.visible });
                    }
                    TabCommand::Pointer(input) if activity.visible => {
                        let _ = remote.send(Request::Pointer {
                            event: input.event.to_owned(),
                            position: input.position,
                            button: input.button,
                            buttons: input.buttons,
                            click_count: input.click_count,
                            modifiers: input.modifiers,
                        });
                    }
                    TabCommand::PointerPosition { position, .. } if activity.visible => {
                        let _ = remote.send(Request::PointerPosition { position });
                    }
                    TabCommand::CancelPointer { .. } => { let _ = remote.send(Request::CancelPointer); }
                    TabCommand::Touch(input) if activity.visible => {
                        // The renderer wire has no touch request: the primary contact reaches the
                        // page as the mouse events a touch screen driver would emulate.
                        let (id, x, y) = input.point;
                        if id == 0 {
                            let (event, buttons) = match input.event {
                                "touchstart" => ("mousedown", 1),
                                "touchmove" => ("mousemove", 1),
                                _ => ("mouseup", 0),
                            };
                            let _ = remote.send(Request::Pointer {
                                event: event.to_owned(),
                                position: (x, y),
                                button: 0,
                                buttons,
                                click_count: i32::from(event == "mousedown"),
                                modifiers: 0,
                            });
                        }
                    }
                    TabCommand::Wheel(input) if activity.visible || input.phase.is_terminal() => {
                        use aries_core::RendererViewportWheelPhase as Phase;
                        let phase = match input.phase {
                            Phase::Unspecified => 0,
                            Phase::Started => 1,
                            Phase::Moved => 2,
                            Phase::Ended => 3,
                            Phase::Cancelled => 4,
                        };
                        let _ = remote.send(Request::Wheel {
                            position: input.position,
                            buttons: input.buttons,
                            delta: input.delta,
                            modifiers: input.modifiers,
                            phase,
                            precise: input.precise,
                        });
                    }
                    TabCommand::Key(input) if activity.focused => {
                        let enter = input.event == "keydown" && input.key == "Enter" && input.modifiers & 0b111 == 0;
                        let text = input.text.or_else(|| enter.then(|| "\r".to_owned()));
                        let _ = remote.send(Request::Key {
                            event: input.event.to_owned(),
                            key: input.key,
                            code: input.code,
                            text,
                            modifiers: input.modifiers,
                            repeat: input.repeat,
                        });
                    }
                    TabCommand::InsertText(text) if activity.focused => {
                        let _ = remote.send(Request::InsertText { text });
                    }
                    // IME composition and edit actions run in the renderer; it reports
                    // the new editor state and the acknowledged sequence in its state.
                    TabCommand::Edit(edit) => {
                        let sequence = edit.sequence;
                        let sent = remote.send(Request::Edit {
                            target: edit.target,
                            revision: edit.revision,
                            sequence,
                            previous: edit.previous,
                            action: edit_action_wire(edit.action),
                        });
                        if sent.is_err() {
                            // No renderer: acknowledge so the window does not wait.
                            tab.state.send_modify(|state| {
                                state.editor_ack = Some(sequence);
                                state.editor = None;
                            });
                        }
                    }
                    TabCommand::SaveResource { url, document } => {
                        // A remote tab's page holds the cookies, so the page
                        // itself starts the download the way a link with
                        // `download` does; the renderer's download machinery
                        // then lands it in the list with its risky-type hold.
                        let id = next_id;
                        next_id += 1;
                        let script = crate::save_media::download_script(&url, document.as_deref());
                        // The answer only says the click happened; the download
                        // arrives through the renderer's own download events.
                        let _ = remote.send(Request::Evaluate { id, script });
                    }
                    TabCommand::Copy { reply, .. } => {
                        let id = next_id;
                        next_id += 1;
                        let script = "String(globalThis.getSelection ? getSelection() : '')".to_owned();
                        if remote.send(Request::Evaluate { id, script }).is_ok() {
                            waiting.insert(id, RemoteReply::Copy(reply));
                            asked.insert(id, Instant::now());
                        } else {
                            let _ = reply.send(None);
                        }
                    }
                    TabCommand::Evaluate { script, reply } => {
                        let id = next_id;
                        next_id += 1;
                        if remote.send(Request::Evaluate { id, script }).is_ok() {
                            waiting.insert(id, RemoteReply::Value(reply));
                            asked.insert(id, Instant::now());
                        } else {
                            let _ = reply.send(Err("renderer is gone".to_owned()));
                        }
                    }
                    TabCommand::Inspect { x, y, reply } => {
                        let id = next_id;
                        next_id += 1;
                        let script = format!("{CONTEXT_PROBE}({x},{y})");
                        if remote.send(Request::Evaluate { id, script }).is_ok() {
                            waiting.insert(id, RemoteReply::Inspect(reply));
                            asked.insert(id, Instant::now());
                        } else {
                            let _ = reply.send(ContextTarget::default());
                        }
                    }
                    TabCommand::ColorScheme(scheme) => {
                        let code = scheme_code(scheme);
                        COLOR_SCHEME.store(code, std::sync::atomic::Ordering::SeqCst);
                        let _ = remote.send(Request::ColorScheme { scheme: code });
                    }
                    TabCommand::Fullscreen(answer) => {
                        let _ = remote.send(match answer {
                            FullscreenAnswer::Done { request, ok } => Request::FullscreenDone { request, ok },
                            FullscreenAnswer::Exited => Request::FullscreenExited,
                        });
                    }
                    TabCommand::PermissionOverrides(entries) => {
                        remember_permission_overrides(&entries);
                        let _ = remote.send(Request::PermissionOverrides {
                            entries: entries
                                .into_iter()
                                .map(|(origin, permission, setting)| (origin, (permission, setting)))
                                .collect(),
                        });
                    }
                    TabCommand::Print { request, reply } => {
                        let id = next_id;
                        next_id += 1;
                        let json = serde_json::to_string(&request).unwrap_or_default();
                        if remote.send(Request::Print { id, json }).is_ok() && remote.current_process().is_some() {
                            // Not in `asked`: a long document may take longer than the sweep allows.
                            waiting.insert(id, RemoteReply::Print(reply));
                        } else {
                            let _ = reply.send(Err("there is no page to print".to_owned()));
                        }
                    }
                    TabCommand::Capture { full_page, reply } => {
                        let id = next_id;
                        next_id += 1;
                        if remote.send(Request::Capture { id, full_page }).is_ok() && remote.current_process().is_some() {
                            waiting.insert(id, RemoteReply::Capture(reply));
                            asked.insert(id, Instant::now());
                        } else {
                            let _ = reply.send(Err("there is no page to capture".to_owned()));
                        }
                    }
                    TabCommand::WaitForPage => {
                        last_pong = Instant::now();
                        tab.state.send_modify(|state| {
                            if state.unresponsive {
                                state.unresponsive = false;
                                if state.error.as_deref() == Some(UNRESPONSIVE_MESSAGE) {
                                    state.error = None;
                                }
                            }
                        });
                    }
                    TabCommand::DropFiles { position, paths, modifiers, .. } if activity.visible => {
                        // The renderer cannot read the user's files; read them here (capped).
                        let read = tokio::task::spawn_blocking(move || {
                            let mut total = 0u64;
                            let mut files = Vec::new();
                            for path in paths {
                                let Some(name) = path.file_name().map(|name| name.to_string_lossy().into_owned()) else { continue };
                                let Ok(metadata) = fs::metadata(&path) else { continue };
                                total += metadata.len();
                                if !metadata.is_file() || total > 48 * 1024 * 1024 {
                                    break;
                                }
                                let Ok(bytes) = fs::read(&path) else { continue };
                                let modified = metadata
                                    .modified()
                                    .ok()
                                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                                    .map_or(0., |duration| duration.as_millis() as f64);
                                files.push(DropFileWire {
                                    mime_type: aries_web_mime::selected_file_mime_type(&name).to_owned(),
                                    name,
                                    last_modified: modified,
                                    bytes: aries_ipc::Bytes(bytes),
                                });
                            }
                            files
                        })
                        .await
                        .unwrap_or_default();
                        if !read.is_empty() {
                            let _ = remote.send(Request::DropFiles { position, modifiers, files: read });
                        }
                    }
                    TabCommand::CompositorWheel(input) => {
                        use aries_core::RendererViewportWheelPhase as Phase;
                        let phase = match input.phase {
                            Phase::Unspecified => 0,
                            Phase::Started => 1,
                            Phase::Moved => 2,
                            Phase::Ended => 3,
                            Phase::Cancelled => 4,
                        };
                        send_compositor(&remote, &aries_compositor::protocol::ToRenderer::Wheel {
                            position: input.position,
                            buttons: input.buttons,
                            delta: input.delta,
                            modifiers: input.modifiers,
                            phase,
                            precise: input.precise,
                        });
                    }
                    TabCommand::CompositorScroll { layer, offset, .. } => {
                        send_compositor(&remote, &aries_compositor::protocol::ToRenderer::Scroll(
                            aries_compositor::ScrollReport {
                                layer: aries_compositor::LayerId(layer),
                                offset: aries_compositor::Point::new(offset.0 as f32, offset.1 as f32),
                                applied_request: 0,
                                user_input_count: 0,
                            },
                        ));
                    }
                    TabCommand::CompositorAnimationEvents(events) => {
                        for event in events {
                            send_compositor(&remote, &aries_compositor::protocol::ToRenderer::Animation(event));
                        }
                    }
                    TabCommand::Inspector(crate::host_inspector::InspectorCommand::Attach { session, sink, reply }) => {
                        let queue = inspector_tx.clone();
                        let name = session.clone();
                        crate::host_inspector::register(&session, remote_key, sink, move |text| {
                            queue.send((name.clone(), text)).is_ok()
                        });
                        let sent = remote.send(Request::Inspector {
                            session: session.clone(),
                            action: aries_process::renderer::INSPECTOR_ATTACH,
                            text: String::new(),
                        });
                        if sent.is_err() {
                            crate::host_inspector::unregister(&session);
                        }
                        let _ = reply.send(sent.map_err(|error| format!("{error:#}")));
                    }
                    TabCommand::Inspector(crate::host_inspector::InspectorCommand::Detach { session }) => {
                        crate::host_inspector::unregister(&session);
                        let _ = remote.send(Request::Inspector {
                            session,
                            action: aries_process::renderer::INSPECTOR_DETACH,
                            text: String::new(),
                        });
                    }
                    TabCommand::DomDebugger { json, reply } => {
                        let id = next_id;
                        next_id += 1;
                        if json.len() <= aries_process::renderer::MAX_EMULATION_JSON
                            && remote.send(Request::DomDebugger { id, json }).is_ok()
                        {
                            waiting.insert(id, RemoteReply::Value(reply));
                            asked.insert(id, Instant::now());
                        } else {
                            let _ = reply.send(Err("renderer is gone".to_owned()));
                        }
                    }
                    TabCommand::Emulation { json, reply } => {
                        let sent = if json.len() > aries_process::renderer::MAX_EMULATION_JSON {
                            Err("the emulation state is too large".to_owned())
                        } else {
                            remote.send(Request::Emulation { json }).map_err(|error| format!("{error:#}"))
                        };
                        let _ = reply.send(sent);
                    }
                    _ => {}
                }
            }
            Some((session, text)) = inspector_rx.recv() => {
                if text.len() <= aries_process::renderer::MAX_INSPECTOR_MESSAGE {
                    let _ = remote.send(Request::Inspector {
                        session,
                        action: aries_process::renderer::INSPECTOR_DISPATCH,
                        text,
                    });
                }
            }
            Some((generation, event, lent)) = incoming.recv() => {
                // A cookie change counts whichever process it comes from: the hub
                // (one jar for every tab) applies it and the other renderers get it.
                if let RendererEvent::SiteStorage { id, origins } = &event {
                    deliver_site_storage(*id, origins.clone());
                    continue;
                }
                if let RendererEvent::CookieChange { bytes } = &event {
                    let origin = remote.process_of(generation);
                    if aries_core::cookie_hub::apply_bytes(&bytes.0) || !aries_core::cookie_hub::is_open() {
                        relay_cookie_change(origin.as_ref(), bytes.0.clone());
                    }
                    continue;
                }
                let from_pending = remote.pending_generation() == Some(generation);
                if generation != remote.generation() && !from_pending {
                    // From a replaced process (already stopped); its slots die with it.
                    continue;
                }
                if from_pending {
                    match &event {
                        // The new process shows its first document (or an error page):
                        // it takes over, the old process is closed.
                        RendererEvent::State(wire) if wire.document != 0 || wire.error.is_some() => {
                            remote.commit_pending();
                            if let Some((push, clear)) = moving.take() {
                                apply_move!(push, clear, false);
                            }
                        }
                        RendererEvent::State(_) | RendererEvent::Ready | RendererEvent::FrameBuffer { .. } => continue,
                        // A page that has not committed gets no permission prompt.
                        RendererEvent::DeviceChoose { id, .. } => {
                            if let Some(process) = remote.process_of(generation) {
                                let _ = process.send(
                                    aries_process::renderer::FIRST_TAB,
                                    &Request::DeviceChosen { id: *id, key: None },
                                );
                            }
                            continue;
                        }
                        RendererEvent::PermissionAsk { id, .. } => {
                            if let Some(process) = remote.process_of(generation) {
                                let _ = process.send(
                                    aries_process::renderer::FIRST_TAB,
                                    &Request::PermissionAnswer { id: *id, allow: false },
                                );
                            }
                            continue;
                        }
                        RendererEvent::Exited => {
                            // The new process died before it showed anything: the old page stays.
                            remote.drop_pending();
                            moving = None;
                            aries_process::flags::note_renderer_failure();
                            tab.state.send_modify(|state| {
                                state.loading = false;
                                state.pending_url = None;
                                state.error = Some("This page could not be opened. Try again.".to_owned());
                            });
                            continue;
                        }
                        _ => {
                            // Frames and other events of a page that has not committed are
                            // not shown; a lent frame goes back to its renderer.
                            if let Some(frame) = lent
                                && let Some(process) = remote.process_of(generation)
                            {
                                let _ = process.send(
                                    aries_process::renderer::PROCESS_TAB,
                                    &Request::ReleaseFrame { set: frame.set, slot: frame.slot },
                                );
                            }
                            continue;
                        }
                    }
                }
                match event {
                    RendererEvent::State(wire) => {
                        if !got_state {
                            got_state = true;
                            last_pong = Instant::now();
                            aries_process::flags::note_renderer_healthy();
                        }
                        // A link to a PDF opens in the viewer page.
                        if let Some(viewer) = wire
                            .pending_url
                            .as_deref()
                            .or(wire.url.as_deref())
                            .and_then(pdf_redirect)
                        {
                            tab.state.send_modify(|state| {
                                state.loading = true;
                                state.pending_url = Some(viewer.clone());
                            });
                            let _ = remote.send(Request::Navigate { url: Some(viewer) });
                            continue;
                        }
                        // Back or Forward across processes: the scroll position and form
                        // values saved when the page was left go back once it has loaded.
                        if let Some((target, text)) = restore.take() {
                            if wire.url.as_deref() == Some(target.as_str()) && !wire.loading {
                                let id = next_id;
                                next_id += 1;
                                let _ = remote.send(Request::Evaluate { id, script: restore_page_script(&text) });
                            } else if wire.url.as_deref() == Some(target.as_str()) || wire.loading || wire.url.is_none() {
                                restore = Some((target, text));
                            }
                        }
                        // A page that moved to another site by itself (a link or a
                        // redirect) must leave this process: open it in the new site's.
                        // A popup with a live opener that has no window link stays (the
                        // native opener link needs both pages in one process). With a link
                        // it moves too: the opener's window object swaps its backend. The
                        // address it is about to load is checked first, so the other
                        // site's page never commits in this process.
                        let linked = remote.keeps_opener()
                            && crate::remote_window::local_link_of(remote_key).is_some();
                        let candidate = if linked {
                            wire.pending_url.as_deref().or(wire.url.as_deref())
                        } else {
                            wire.url.as_deref().filter(|_| !remote.keeps_opener())
                        };
                        let moved = candidate
                            .filter(|_| !remote.has_pending())
                            .and_then(|address| {
                                moves_to_other_process(remote.site().as_deref(), address).then(|| address.to_owned())
                            });
                        if let Some(address) = moved {
                            prepare_window_move!();
                            if remote.navigate(&address).is_ok() {
                                // The old process stops loading the other site's page; the new
                                // one loads it and takes over when it shows its first document.
                                let _ = remote.send(Request::Stop);
                                moved_to_new_process!(true, true);
                                tab.state.send_modify(|state| {
                                    state.loading = true;
                                    state.pending_url = Some(address.clone());
                                });
                                continue;
                            }
                        }
                        last_url = wire.url.clone();
                        let navigation = wire
                            .url
                            .as_deref()
                            .and_then(|address| url::Url::parse(address).ok())
                            .map(|url| RendererViewportNavigation {
                                url,
                                title: wire.title.clone(),
                                favicon_urls: Arc::from(Vec::<url::Url>::new()),
                                can_go_back: wire.can_go_back || !back.is_empty(),
                                can_go_forward: wire.can_go_forward || !forward.is_empty(),
                            });
                        let document = (wire.document != 0)
                            .then(|| aries_core::page::remote_document_identity(wire.document));
                        let editor = wire
                            .editor
                            .clone()
                            .filter(|_| activity.focused)
                            .map(editor_from_wire);
                        tab.state.send_modify(|state| {
                            state.navigation = navigation;
                            state.document = document;
                            state.loading = wire.loading;
                            state.pending_url = wire.pending_url.clone();
                            if wire.error.is_some() || !wire.loading {
                                state.error = wire.error.clone();
                            }
                            // Caret, selection and IME state of the focused control.
                            state.editor = editor;
                            if wire.editor_ack.is_some() {
                                state.editor_ack = wire.editor_ack;
                            }
                        });
                        page = wire;
                    }
                    RendererEvent::Frame { .. } => {
                        if let Some(frame) = lent {
                            let process = remote
                                .current_process()
                                .map_or_else(std::sync::Weak::new, |process| Arc::downgrade(&process));
                            let (document, viewport_revision, sequence) =
                                (frame.document, frame.viewport_revision, frame.sequence);
                            let (width, height) = (frame.width, frame.height);
                            let band_versions = frame.band_versions.clone();
                            let (scroll_offset, scroll_range) = (frame.scroll_offset, frame.scroll_range);
                            // No copy: the window reads the renderer's slot. The
                            // previous frame's slot is released when it is dropped.
                            tab.viewport.publish_external(aries_core::page::ExternalFrame {
                                document: aries_core::page::remote_document_identity(document),
                                viewport_revision,
                                sequence,
                                width,
                                height,
                                storage: Box::new(LentSlot { frame, process }),
                                band_versions,
                                scroll_offset,
                                scroll_range,
                            });
                        }
                    }
                    RendererEvent::Cursor { kind, document, viewport_revision } => {
                        let cursor = kind
                            .and_then(|kind| CURSOR_KINDS.get(usize::from(kind)).copied())
                            .map(|kind| aries_core::RendererViewportCursor {
                                document: aries_core::page::remote_document_identity(document),
                                viewport_revision,
                                kind,
                            });
                        tab.viewport.publish_external_cursor(cursor);
                    }
                    RendererEvent::TickRequest { request } => {
                        tab.viewport.publish_external_display_tick_request(request);
                    }
                    RendererEvent::Favicon { icon } => {
                        let image = icon
                            .and_then(|icon| image::RgbaImage::from_raw(icon.width, icon.height, icon.bgra.0))
                            .map(|pixels| Arc::new(gpui::RenderImage::new([image::Frame::new(pixels)])));
                        tab.state.send_modify(|state| state.favicon = image);
                    }
                    RendererEvent::Popup { url, background } => {
                        let _ = events.send(BrowserEvent::RemotePopup { url, background });
                    }
                    RendererEvent::PopupOpened { tab: popup_tab, background, link, name } => {
                        if let Some(process) = remote.current_process() {
                            let _ = events.send(BrowserEvent::RemotePopupTab {
                                popup: RemotePopup {
                                    process,
                                    tab: popup_tab,
                                    opener_key: remote_key,
                                    link: Some(link).filter(|link| crate::remote_window::valid_link(link)),
                                    name,
                                },
                                background,
                            });
                        }
                    }
                    RendererEvent::RemoteWindow { json } => {
                        // The router checks links and origins; it may ask the window
                        // to open a cross-site popup for this tab.
                        let site = remote.site();
                        if site != routed_site {
                            crate::remote_window::set_tab_site(remote_key, site.clone());
                            routed_site = site;
                        }
                        crate::remote_window::route(remote_key, &json, &|request| match request {
                            crate::remote_window::ToWindow::OpenPopup { url, link } => {
                                let _ = events.send(BrowserEvent::RemoteOpenerPopup { url, link });
                            }
                        });
                    }
                    RendererEvent::PermissionAsk { id, origin, kinds } => {
                        use crate::browser::permission_prompt::{self as prompts, PermissionKind as Kind};
                        use aries_process::renderer as codes;
                        let Some((process, process_tab)) = remote.current() else { continue };
                        // The renderer may only ask for its own site's origin: a saved "allow"
                        // of another site must not reach a compromised renderer.
                        let own_origin = url::Url::parse(&origin).ok().is_some_and(|url| {
                            matches!(url.scheme(), "http" | "https")
                                && remote.site().is_some_and(|site| site == remote_site(&url))
                        });
                        let kinds: Vec<Kind> = kinds
                            .iter()
                            .filter_map(|code| match *code {
                                codes::PERMISSION_CAMERA => Some(Kind::Camera),
                                codes::PERMISSION_MICROPHONE => Some(Kind::Microphone),
                                codes::PERMISSION_GEOLOCATION => Some(Kind::Geolocation),
                                codes::PERMISSION_NOTIFICATIONS => Some(Kind::Notifications),
                                codes::PERMISSION_CLIPBOARD_READ => Some(Kind::ClipboardRead),
                                codes::PERMISSION_MIDI => Some(Kind::Midi),
                                codes::PERMISSION_SENSORS => Some(Kind::Sensors),
                                codes::PERMISSION_DEVICES => Some(Kind::Devices),
                                _ => None,
                            })
                            .collect();
                        if !own_origin || kinds.is_empty() || permission_prompts.saturating_sub(permission_done.get()) >= 4 {
                            let _ = process.send(process_tab, &Request::PermissionAnswer { id, allow: false });
                            continue;
                        }
                        permission_prompts += 1;
                        let answer = prompts::request(prompts::PermissionRequest {
                            // As for pages in this process: the bubble shows on the tab in front.
                            tab: prompts::foreground_tab(),
                            origin,
                            kinds,
                        });
                        let finished = permission_done.clone();
                        tokio::task::spawn_local(async move {
                            let allow = matches!(answer.await, Ok(prompts::PermissionAnswer::Allow));
                            let _ = process.send(process_tab, &Request::PermissionAnswer { id, allow });
                            finished.set(finished.get() + 1);
                        });
                    }
                    RendererEvent::DeviceChoose { id, origin, kind, candidates } => {
                        let Some((process, process_tab)) = remote.current() else { continue };
                        // As for permissions: only the renderer's own site may ask.
                        let own_origin = url::Url::parse(&origin).ok().is_some_and(|url| {
                            matches!(url.scheme(), "http" | "https")
                                && remote.site().is_some_and(|site| site == remote_site(&url))
                        });
                        if !own_origin {
                            let _ = process.send(process_tab, &Request::DeviceChosen { id, key: None });
                            continue;
                        }
                        let devices: Vec<crate::browser::ChooserDevice> = candidates
                            .into_iter()
                            .map(|(key, (name, detail))| crate::browser::ChooserDevice { key, name, detail })
                            .collect();
                        let _ = thread::Builder::new().name("aries-device-chooser".into()).spawn(move || {
                            let key = crate::browser::choose_device(&origin, &kind, devices);
                            let _ = process.send(process_tab, &Request::DeviceChosen { id, key });
                        });
                    }
                    RendererEvent::Closed => {
                        let _ = events.send(BrowserEvent::CloseRemoteTab(remote_key));
                    }
                    RendererEvent::Activate => {
                        let _ = events.send(BrowserEvent::ActivateRemoteTab(remote_key));
                    }
                    RendererEvent::Download { id, name, source, path } => {
                        downloads.adopt_finished_remote(remote_key, id, &staging, std::path::Path::new(&path), &name, &source);
                    }
                    RendererEvent::DownloadProgress { id, name, source, received, total, paused, insecure } => {
                        use crate::downloads::{RemoteAction, RemoteProgress};
                        let Some((process, process_tab)) = remote.current() else { continue };
                        // Pause, resume and cancel from the downloads list go back to the renderer.
                        let control: Rc<dyn Fn(RemoteAction)> = Rc::new(move |action| {
                            let code = match action {
                                RemoteAction::Pause => 0,
                                RemoteAction::Resume => 1,
                                RemoteAction::Cancel => 2,
                            };
                            let _ = process.send(process_tab, &Request::DownloadControl { id, action: code });
                        });
                        downloads.remote_progress(
                            remote_key,
                            id,
                            RemoteProgress { name, source, received, total, paused, insecure },
                            control,
                        );
                    }
                    RendererEvent::DownloadEnded { id, canceled, message } => {
                        use crate::downloads::RemoteEnd;
                        downloads.remote_ended(
                            remote_key,
                            id,
                            if canceled { RemoteEnd::Canceled } else { RemoteEnd::Failed(message) },
                        );
                    }
                    RendererEvent::EvalResult { id, ok, text } => {
                        asked.remove(&id);
                        match waiting.remove(&id) {
                            Some(RemoteReply::Value(reply)) => {
                                let value = if ok {
                                    serde_json::from_str(&text).map_err(|error| error.to_string())
                                } else {
                                    Err(text)
                                };
                                let _ = reply.send(value);
                            }
                            Some(RemoteReply::Copy(reply)) => {
                                let selected = serde_json::from_str::<serde_json::Value>(&text)
                                    .ok()
                                    .filter(|_| ok)
                                    .and_then(|value| probe_value(&value).as_str().map(str::to_owned))
                                    .filter(|selected| !selected.is_empty());
                                let _ = reply.send(selected);
                            }
                            Some(RemoteReply::Inspect(reply)) => {
                                let target = serde_json::from_str::<serde_json::Value>(&text)
                                    .ok()
                                    .filter(|_| ok)
                                    .map(|value| ContextTarget::from_probe(&value))
                                    .unwrap_or_default();
                                let _ = reply.send(target);
                            }
                            Some(RemoteReply::Capture(reply)) => {
                                let _ = reply.send(Err("unexpected answer".to_owned()));
                            }
                            Some(RemoteReply::Print(reply)) => {
                                let _ = reply.send(Err("unexpected answer".to_owned()));
                            }
                            None => {}
                        }
                    }
                    RendererEvent::Exited => {
                        // The page's process ended (a crash, or it was stopped). Only this
                        // tab is affected: show a crashed page with Reload, which starts a new
                        // process for the same address. A process that never showed a page
                        // counts as a failed start (three in a row move new tabs in process).
                        tab.viewport.clear_external();
                        tile_raster.fail_all();
                        remote_tree = None;
                        downloads.remote_owner_gone(remote_key);
                        if remote.has_pending() {
                            // Another process is already loading the next page: it shows when it commits.
                            remote.close_shown();
                            got_state = false;
                            page = StateWire::default();
                            asked.clear();
                            for (_, reply) in waiting.drain() {
                                fail_reply(reply, "renderer is gone");
                            }
                            continue;
                        }
                        remote.close_shown();
                        crate::host_inspector::close_owner(remote_key);
                        let gave_up = !got_state && aries_process::flags::note_renderer_failure();
                        got_state = false;
                        // The renderer's own history is gone; the tab's saved stacks serve back and forward.
                        page = StateWire::default();
                        tab.state.send_modify(|state| {
                            state.loading = false;
                            state.pending_url = None;
                            state.editor = None;
                            state.error = Some(if gave_up {
                                "Pages could not start. Open a new tab to continue.".to_owned()
                            } else {
                                "This page crashed. Reload to try again.".to_owned()
                            });
                        });
                        // Answers that will never come.
                        asked.clear();
                        for (_, reply) in waiting.drain() {
                            fail_reply(reply, "renderer is gone");
                        }
                    }
                    RendererEvent::Inspector { session, text } => {
                        crate::host_inspector::deliver_from_renderer(remote_key, &session, text);
                    }
                    RendererEvent::Printed { id, message, pdf, pages, thumbs } => {
                        asked.remove(&id);
                        if let Some(RemoteReply::Print(reply)) = waiting.remove(&id) {
                            let _ = reply.send(if message.is_empty() {
                                Ok(crate::print::PrintOutput {
                                    pdf: pdf.map(|pdf| pdf.0),
                                    pages: pages as usize,
                                    thumbs: thumbs
                                        .iter()
                                        .filter_map(|thumb| crate::print::unpack_thumbnail(&thumb.0))
                                        .collect(),
                                })
                            } else {
                                Err(message)
                            });
                        }
                    }
                    RendererEvent::PrintRequested => {
                        let _ = events.send(BrowserEvent::PrintRequested { remote_key: Some(remote_key), document: None });
                    }
                    RendererEvent::Fullscreen { request, enter } => {
                        let _ = events.send(BrowserEvent::Fullscreen { remote_key: Some(remote_key), request, enter });
                    }
                    RendererEvent::Captured { id, png } => {
                        asked.remove(&id);
                        if let Some(RemoteReply::Capture(reply)) = waiting.remove(&id) {
                            let _ = reply.send(png.map(|png| png.0).ok_or_else(|| "the page could not be captured".to_owned()));
                        }
                    }
                    RendererEvent::Pong { .. } => {
                        last_pong = Instant::now();
                        tab.state.send_if_modified(|state| {
                            if !state.unresponsive {
                                return false;
                            }
                            state.unresponsive = false;
                            if state.error.as_deref() == Some(UNRESPONSIVE_MESSAGE) {
                                state.error = None;
                            }
                            true
                        });
                    }
                    // Handled before the generation check.
                    RendererEvent::CookieChange { .. } => {}
                    RendererEvent::Ready | RendererEvent::FrameBuffer { .. } => {}
                    // Layer commits, compositor animations and tile replies.
                    RendererEvent::Compositor { bytes } => {
                        use aries_compositor::protocol::FromRenderer;
                        match <FromRenderer as aries_ipc::Wire>::from_bytes(&bytes.0) {
                            Ok(FromRenderer::Commit { document, viewport_revision, tree }) => {
                                remote_tree = Some((document, viewport_revision, Arc::new(tree)));
                            }
                            Ok(FromRenderer::Animation(aries_compositor::AnimationCommand::Sync(specs))) => {
                                remote_animations = specs.into();
                            }
                            Ok(
                                reply @ (FromRenderer::TileReady { .. }
                                | FromRenderer::TileReadyShm { .. }
                                | FromRenderer::TileFailed { .. }),
                            ) => {
                                let shm = lent.as_ref().map(|frame| frame.buffer.as_slice());
                                tile_raster.deliver_with_shm(reply, shm);
                                continue;
                            }
                            Ok(FromRenderer::Animation(_)) => continue,
                            Err(error) => {
                                eprintln!("aries: refused a compositor message from a renderer: {error}");
                                continue;
                            }
                        }
                        if let Some((document, viewport_revision, tree)) = &remote_tree {
                            let raster: Arc<dyn aries_compositor::TileRaster> = tile_raster.clone();
                            tab.viewport.publish_external_compositor(aries_core::page::compositor::CompositorCommit {
                                document: aries_core::page::remote_document_identity(*document),
                                viewport_revision: *viewport_revision,
                                tree: Arc::clone(tree),
                                animations: Arc::clone(&remote_animations),
                                raster,
                                store: Arc::default(),
                                capture_origin: (0.0, 0.0),
                                capture_size: (0.0, 0.0),
                            });
                        }
                    }
                    RendererEvent::SiteStorage { .. } => {}
                }
            }
            // W20: the other end of a window link wants something from this tab.
            Some(request) = router_rx.recv() => match request {
                crate::remote_window::ToTab::Deliver(json) => {
                    let _ = remote.send(Request::RemoteWindowDeliver { json });
                }
                crate::remote_window::ToTab::Navigate(url) => {
                    tab.state.send_modify(|state| {
                        state.loading = true;
                        state.pending_url = Some(url.clone());
                    });
                    // Page-initiated: a popup keeps its opener link.
                    prepare_window_move!();
                    if let Ok(true) = remote.navigate(&url) {
                        moved_to_new_process!(true, true);
                    }
                }
                crate::remote_window::ToTab::Focus => {
                    let _ = events.send(BrowserEvent::ActivateRemoteTab(remote_key));
                }
                crate::remote_window::ToTab::Close => {
                    let _ = events.send(BrowserEvent::CloseRemoteTab(remote_key));
                }
            },
            tick = async {
                if let Some(clock) = &mut tab.display_ticks
                    && clock.changed().await.is_ok()
                {
                    return *clock.borrow_and_update();
                }
                pending().await
            }, if activity.visible && surface.is_some() => {
                let (revision, _) = tick;
                let _ = remote.send(Request::DisplayTick { revision });
            }
        }
    }
    // W20: the other ends of this tab's window links see `closed`.
    crate::remote_window::unregister_tab(remote_key);
    crate::host_inspector::close_owner(remote_key);
    remote.close();
    tab.viewport.clear_external();
}

// ===== end W20 processes =====

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::{Download, DownloadCommand, DownloadState};
    use aries_core::RendererViewportCursorKind;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    async fn read_http_request(
        socket: &mut BufReader<tokio::net::TcpStream>,
    ) -> Result<(String, Option<String>)> {
        let mut line = String::new();
        socket.read_line(&mut line).await?;
        let path = line
            .split_whitespace()
            .nth(1)
            .context("HTTP request target")?
            .to_owned();
        let mut referer = None;
        loop {
            line.clear();
            if socket.read_line(&mut line).await? == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("referer")
            {
                referer = Some(value.trim().to_owned());
            }
        }
        Ok((path, referer))
    }

    async fn download_matching(
        entries: &mut watch::Receiver<Vec<Download>>,
        matches: impl Fn(&Download) -> bool,
    ) -> Result<Download> {
        let entries = tokio::time::timeout(
            Duration::from_secs(10),
            entries.wait_for(|entries| entries.iter().any(&matches)),
        )
        .await??;
        entries
            .iter()
            .find(|entry| matches(entry))
            .cloned()
            .context("download entry")
    }

    fn navigate(tab: &TabConnection, url: impl Into<String>) -> Result<()> {
        tab.commands
            .send(TabCommand::Navigate(Some(url.into())))
            .map_err(|_| anyhow::anyhow!("navigate to download fixture"))
    }

    #[tokio::test]
    async fn large_data_download_keeps_cross_tab_download_delivery_available() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (host, _events) =
            BrowserHost::start_with_download_directory(None, directory.path().to_owned(), None)?;
        let mut entries = host.downloads.entries.clone();
        let data_tab = host.open_tab()?;
        navigate(
            &data_tab,
            "data:text/html,<body><script>const link=document.createElement('a');link.download='large.bin';link.href='data:application/octet-stream;base64,'+'A'.repeat(16*1024*1024);document.body.append(link);link.click()</script>",
        )?;
        let large = download_matching(&mut entries, |entry| {
            entry.name == "large.bin" && !entry.is_active()
        })
        .await
        .context("large data download")?;
        let DownloadState::Complete(path) = large.state else {
            anyhow::bail!("large data download did not complete");
        };
        let contents = fs::read(path)?;
        assert_eq!(contents.len(), 12 * 1024 * 1024);
        assert!(contents.iter().all(|byte| *byte == 0));
        drop(data_tab);

        let blob_tab = host.open_tab()?;
        navigate(
            &blob_tab,
            "data:text/html,<body><script>const link=document.createElement('a');link.download='small.txt';link.href=URL.createObjectURL(new Blob(['small']));document.body.append(link);link.click();URL.revokeObjectURL(link.href)</script>",
        )?;
        let small = download_matching(&mut entries, |entry| {
            entry.name == "small.txt" && !entry.is_active()
        })
        .await
        .context("Blob download in a different tab")?;
        let DownloadState::Complete(path) = small.state else {
            anyhow::bail!("Blob download after large data download did not complete");
        };
        assert_eq!(fs::read(path)?, b"small");
        Ok(())
    }

    #[tokio::test]
    async fn http_downloads_use_the_effective_link_referrer_policy() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (host, _events) =
            BrowserHost::start_with_download_directory(None, directory.path().to_owned(), None)?;
        let mut entries = host.downloads.entries.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let (requests, mut captures) = mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            for _ in 0..6 {
                let (socket, _) = listener.accept().await?;
                let mut socket = BufReader::new(socket);
                let (path, referer) = read_http_request(&mut socket).await?;
                let body = match path.as_str() {
                    "/document?token=secret" => {
                        r#"<meta name="referrer" content="no-referrer"><a id="d" download="document.txt" href="/export-document"></a><script>d.click()</script>"#
                    }
                    "/link?token=secret" => {
                        r#"<meta name="referrer" content="unsafe-url"><a id="d" referrerpolicy="origin" download="link.txt" href="/export-link"></a><script>d.click()</script>"#
                    }
                    "/relation?token=secret" => {
                        r#"<meta name="referrer" content="unsafe-url"><a id="d" rel="noreferrer" referrerpolicy="unsafe-url" download="relation.txt" href="/export-relation"></a><script>d.click()</script>"#
                    }
                    _ => {
                        assert!(path.starts_with("/export-"), "{path}");
                        requests.send((path, referer))?;
                        "export"
                    }
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await?;
            }
            Ok::<_, anyhow::Error>(())
        });
        for (name, expected) in [
            ("document", None),
            ("link", Some(format!("{origin}/"))),
            ("relation", None),
        ] {
            let tab = host.open_tab()?;
            navigate(&tab, format!("{origin}/{name}?token=secret"))?;
            let (path, referer) = tokio::time::timeout(Duration::from_secs(10), captures.recv())
                .await?
                .context("download request")?;
            assert_eq!(path, format!("/export-{name}"));
            assert_eq!(referer, expected, "{name} download");
            let entry = download_matching(&mut entries, |entry| {
                entry.name == format!("{name}.txt") && !entry.is_active()
            })
            .await?;
            assert!(matches!(entry.state, DownloadState::Complete(_)));
        }
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn background_navigation_download_works_without_a_viewport_subscription() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (host, _events) =
            BrowserHost::start_with_download_directory(None, directory.path().to_owned(), None)?;
        let mut tab = host.open_tab()?;
        let mut entries = host.downloads.entries.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/source", listener.local_addr()?);
        let (started, gate_requested) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await?;
            let mut socket = BufReader::new(socket);
            assert_eq!(read_http_request(&mut socket).await?.0, "/source");
            let body = b"<script>fetch('/release').then(r=>r.text()).then(()=>location.assign('/attachment'))</script>";
            socket.write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            ).as_bytes()).await?;
            socket.write_all(body).await?;
            drop(socket);

            let (socket, _) = listener.accept().await?;
            let mut socket = BufReader::new(socket);
            assert_eq!(read_http_request(&mut socket).await?.0, "/release");
            started.send(()).expect("notify test of pending fetch");
            gate.await?;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await?;
            drop(socket);

            let (socket, _) = listener.accept().await?;
            let mut socket = BufReader::new(socket);
            assert_eq!(read_http_request(&mut socket).await?.0, "/attachment");
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=background.txt\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbody").await?;
            Ok::<_, anyhow::Error>(())
        });
        navigate(&tab, url)?;
        tokio::time::timeout(Duration::from_secs(5), gate_requested).await??;
        tokio::time::timeout(
            Duration::from_secs(5),
            tab.state.wait_for(|state| !state.loading),
        )
        .await??;
        release.send(()).expect("release the background navigation");
        let entry = download_matching(&mut entries, |entry| {
            entry.name == "background.txt" && !entry.is_active()
        })
        .await?;
        let DownloadState::Complete(path) = entry.state else {
            anyhow::bail!("background attachment did not complete");
        };
        assert_eq!(fs::read(path)?, b"body");
        server.await??;
        Ok(())
    }

    #[tokio::test]
    async fn attachment_download_survives_tab_close_and_blob_does_not_overwrite_it() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (host, _events) =
            BrowserHost::start_with_download_directory(None, directory.path().to_owned(), None)?;
        let tab = host.open_tab()?;
        let mut entries = host.downloads.entries.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let target = format!("http://{}/attachment", listener.local_addr()?);
        let (finish, hold) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await?;
            let mut request = [0; 4096];
            let size = client.read(&mut request).await?;
            assert!(request[..size].starts_with(b"GET /attachment "));
            client.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=report.txt\r\nContent-Length: 7\r\nConnection: close\r\n\r\nnet").await?;
            hold.await?;
            client.write_all(b"work").await?;
            Ok::<_, anyhow::Error>(())
        });
        tab.commands
            .send(TabCommand::Navigate(Some(target)))
            .map_err(|_| anyhow::anyhow!("navigate to attachment"))?;
        let entry = download_matching(&mut entries, |entry| {
            entry.name == "report.txt" && entry.total == Some(7) && entry.received == 3
        })
        .await?;
        assert!(entry.is_active());
        drop(tab);
        finish
            .send(())
            .map_err(|_| anyhow::anyhow!("release response body"))?;
        server.await??;
        let entry = download_matching(&mut entries, |current| {
            current.id == entry.id && !current.is_active()
        })
        .await?;
        assert!(matches!(entry.state, DownloadState::Complete(_)));
        assert_eq!(fs::read(directory.path().join("report.txt"))?, b"network");

        let tab = host.open_tab()?;
        let script = "data:text/html,<body><script>const link=document.createElement('a');link.download='report.txt';link.href=URL.createObjectURL(new Blob(['blob']));document.body.append(link);link.click();URL.revokeObjectURL(link.href)</script>";
        tab.commands
            .send(TabCommand::Navigate(Some(script.to_owned())))
            .map_err(|_| anyhow::anyhow!("navigate to Blob fixture"))?;
        let blob = download_matching(&mut entries, |current| {
            current.id != entry.id && !current.is_active()
        })
        .await?;
        assert!(matches!(blob.state, DownloadState::Complete(_)));
        assert_eq!(blob.name, "report (1).txt");
        assert_eq!(fs::read(directory.path().join("report.txt"))?, b"network");
        assert_eq!(fs::read(directory.path().join("report (1).txt"))?, b"blob");
        Ok(())
    }

    async fn start_stalled_download(
        host: &BrowserHost,
    ) -> Result<(TabConnection, Download, JoinHandle<std::io::Result<usize>>)> {
        let tab = host.open_tab()?;
        let mut entries = host.downloads.entries.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let target = format!("http://{}/slow", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await?;
            let mut request = [0; 4096];
            let _ = client.read(&mut request).await?;
            client.write_all(b"HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=slow.dat\r\nContent-Length: 8192\r\nConnection: close\r\n\r\npartial").await?;
            client.read(&mut request).await
        });
        navigate(&tab, target)?;
        let entry = download_matching(&mut entries, |entry| {
            entry.name == "slow.dat" && entry.is_active() && entry.received == 7
        })
        .await?;
        Ok((tab, entry, server))
    }

    #[tokio::test]
    async fn canceling_a_download_removes_the_partial_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (host, _events) =
            BrowserHost::start_with_download_directory(None, directory.path().to_owned(), None)?;
        let (_tab, entry, server) = start_stalled_download(&host).await?;
        let mut entries = host.downloads.entries.clone();
        host.downloads.send(DownloadCommand::Cancel(entry.id));
        let entry = download_matching(&mut entries, |current| {
            current.id == entry.id && !current.is_active()
        })
        .await?;
        assert!(matches!(entry.state, DownloadState::Canceled));
        assert!(fs::read_dir(directory.path())?.next().is_none());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), server).await???,
            0
        );
        Ok(())
    }

    #[tokio::test]
    async fn quitting_cancels_partial_downloads_and_flushes_the_latest_history() -> Result<()> {
        let root = tempfile::tempdir()?;
        let profile = root.path().join("profile");
        let directory = root.path().join("downloads");
        let (host, _events) = BrowserHost::start_with_download_directory(
            Some(profile.clone()),
            directory.clone(),
            None,
        )?;
        let finished_tab = host.open_tab()?;
        let mut entries = host.downloads.entries.clone();
        navigate(
            &finished_tab,
            "data:text/html,<body><script>const link=document.createElement('a');link.download='done.txt';link.href='data:,done';document.body.append(link);link.click()</script>",
        )?;
        let finished = download_matching(&mut entries, |entry| {
            entry.name == "done.txt" && !entry.is_active()
        })
        .await?;
        assert!(matches!(finished.state, DownloadState::Complete(_)));

        let (_tab, _, server) = start_stalled_download(&host).await?;
        host.downloads.send(DownloadCommand::Clear);
        host.shutdown();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), server).await???,
            0
        );
        assert_eq!(fs::read(directory.join("done.txt"))?, b"done");
        assert_eq!(fs::read_dir(&directory)?.count(), 1);
        let (restored, _restored_events) =
            BrowserHost::start_with_download_directory(Some(profile), directory, None)?;
        let mut entries = restored.downloads.entries.clone();
        let canceled = download_matching(&mut entries, |entry| entry.name == "slow.dat").await?;
        assert!(matches!(canceled.state, DownloadState::Canceled));
        assert_eq!(entries.borrow().len(), 1);
        Ok(())
    }

    fn click(tab: &TabConnection, modifiers: u8) -> Result<()> {
        let (document, viewport_revision) = tab
            .viewport
            .read(|frame| {
                frame
                    .pixels
                    .map(|_| (frame.document, frame.viewport_revision))
            })
            .flatten()
            .context("no displayed viewport for the popup link")?;
        for (event, buttons) in [("mousedown", 1), ("mouseup", 0)] {
            tab.commands
                .send(TabCommand::Pointer(RendererViewportPointerInput {
                    document,
                    viewport_revision,
                    event,
                    position: (12., 10.),
                    button: 0,
                    buttons,
                    click_count: 1,
                    modifiers,
                }))
                .map_err(|_| anyhow::anyhow!("click popup link"))?;
        }
        Ok(())
    }

    async fn next_popup(
        events: &mut mpsc::UnboundedReceiver<BrowserEvent>,
    ) -> Result<Box<RendererPopupActivationParts>> {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .context("waiting for popup activation")?
            .context("browser host closed before the click opened a tab")?;
        let BrowserEvent::Popup(popup) = event else {
            anyhow::bail!("expected a popup action from the click");
        };
        Ok(popup)
    }

    async fn wait_for_navigation(
        tab: &TabConnection,
        url: &str,
        title: &str,
    ) -> Result<RendererDocumentLifecycleIdentity> {
        let mut updates = tab.state.clone();
        let result = tokio::time::timeout(
            Duration::from_secs(8),
            updates.wait_for(|state| {
                state.error.is_some()
                    || state
                        .navigation
                        .as_ref()
                        .is_some_and(|nav| nav.url.as_str() == url && nav.title == title)
            }),
        )
        .await;
        let state = result.with_context(|| {
            format!(
                "waiting for {url} with title {title:?}, saw {:?}",
                tab.state.borrow().navigation
            )
        })??;
        anyhow::ensure!(
            state.error.is_none(),
            "tab failed to navigate: {:?}",
            state.error
        );
        state.document.context("tab has a committed document")
    }

    async fn show_tab(
        tab: &mut TabConnection,
        title: &str,
        revision: u64,
        color: [u8; 4],
    ) -> Result<RendererDocumentLifecycleIdentity> {
        let mut frames = tab.viewport.subscribe();
        tab.commands
            .send(TabCommand::Activity(DocumentActivity::new(true, true)))
            .map_err(|_| anyhow::anyhow!("show tab"))?;
        tab.commands
            .send(TabCommand::Viewport {
                surface: ViewportSurface {
                    inner_width: 40,
                    inner_height: 30,
                    device_pixel_ratio: 2.,
                    ..ViewportSurface::default()
                },
                revision,
                pointer_position: None,
            })
            .map_err(|_| anyhow::anyhow!("resize tab"))?;
        let state = tokio::time::timeout(
            Duration::from_secs(5),
            tab.state.wait_for(|state| {
                state
                    .navigation
                    .as_ref()
                    .is_some_and(|nav| nav.title == title)
            }),
        )
        .await??;
        let document = state.document.context("tab has a committed document")?;
        drop(state);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Some(())) = tab.viewport.read(|frame| {
                    if frame.document != document || frame.viewport_revision != revision {
                        return None;
                    }
                    let pixels = frame.pixels?;
                    assert_eq!((frame.layout.width, frame.layout.height), (80, 60));
                    assert_eq!(pixels.len(), 80 * 60 * 4);
                    assert_eq!(pixels[..4], color);
                    Some(())
                }) {
                    break Ok::<_, watch::error::RecvError>(());
                }
                frames.changed().await?;
            }
        })
        .await??;
        Ok(document)
    }

    #[tokio::test]
    async fn tabs_keep_their_documents_and_present_bgra_at_the_requested_scale() -> Result<()> {
        let (host, _events) = BrowserHost::start(None, None)?;
        let (mut red, mut blue) = (host.open_tab()?, host.open_tab()?);
        red.commands
            .send(TabCommand::Navigate(Some(
                "data:text/html,<title>Red</title><style>html{background:red}</style>".into(),
            )))
            .map_err(|_| anyhow::anyhow!("load red tab"))?;
        blue.commands
            .send(TabCommand::Navigate(Some(
                "data:text/html,<title>Blue</title><style>html{background:blue}</style>".into(),
            )))
            .map_err(|_| anyhow::anyhow!("load blue tab"))?;
        let red_document = show_tab(&mut red, "Red", 1, [0, 0, 255, 255]).await?;
        let mut red_frames = red.viewport.subscribe();
        red.commands
            .send(TabCommand::Activity(DocumentActivity::new(false, false)))
            .map_err(|_| anyhow::anyhow!("hide red tab"))?;
        tokio::time::timeout(Duration::from_secs(5), async {
            while red.viewport.read(|_| ()).is_some() {
                red_frames.changed().await?;
            }
            Ok::<_, watch::error::RecvError>(())
        })
        .await??;
        let blue_document = show_tab(&mut blue, "Blue", 2, [255, 0, 0, 255]).await?;
        assert_ne!(red_document, blue_document);
        drop(blue);
        assert_eq!(
            show_tab(&mut red, "Red", 3, [0, 0, 255, 255]).await?,
            red_document
        );
        Ok(())
    }

    #[tokio::test]
    async fn script_closes_auxiliary_window_through_browser_host_without_protocol() -> Result<()> {
        let (host, mut events) = BrowserHost::start(None, None)?;
        let mut tab = host.open_tab()?;
        let page = concat!(
            "data:text/html,<title>Auxiliary close</title>",
            r#"<a href='about:blank' onclick='const child = window.open("about:blank");"#,
            "child.close(); return false'>Open and close</a>",
        );
        navigate(&tab, page)?;
        show_tab(&mut tab, "Auxiliary close", 1, [255; 4]).await?;
        click(&tab, 0)?;
        let closed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await {
                    Some(BrowserEvent::ClosePopup(window)) => break Ok(window),
                    Some(BrowserEvent::Popup(_)) => {}
                    Some(_) => {}
                    None => {
                        break Err(anyhow::anyhow!(
                            "browser host closed before the script's close request"
                        ));
                    }
                }
            }
        })
        .await??;
        assert!(closed.is_closed());
        Ok(())
    }

    #[tokio::test]
    async fn viewport_resize_uses_the_pointer_position_for_its_revision() -> Result<()> {
        let (host, _events) = BrowserHost::start(None, None)?;
        let mut tab = host.open_tab()?;
        let html = concat!(
            "data:text/html,<title>Cursor</title><style>",
            "body{margin:0}div{display:inline-block;width:40px;height:40px;cursor:crosshair}",
            "div+div{cursor:text}</style><div></div><div></div>"
        );
        tab.commands
            .send(TabCommand::Navigate(Some(html.into())))
            .map_err(|_| anyhow::anyhow!("load cursor tab"))?;
        let document = show_tab(&mut tab, "Cursor", 1, [255; 4]).await?;
        let mut updates = tab.viewport.subscribe();

        for (revision, width, x) in [(2, 84, 16.), (3, 88, 60.)] {
            tab.commands
                .send(TabCommand::Viewport {
                    surface: ViewportSurface {
                        inner_width: width,
                        inner_height: 60,
                        ..ViewportSurface::default()
                    },
                    revision,
                    pointer_position: Some((x, 16.)),
                })
                .map_err(|_| anyhow::anyhow!("resize cursor tab"))?;
        }

        let cursor = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(cursor) = tab
                    .viewport
                    .cursor()
                    .filter(|cursor| cursor.viewport_revision == 3)
                {
                    break Ok::<_, watch::error::RecvError>(cursor);
                }
                updates.changed().await?;
            }
        })
        .await??;
        assert_eq!(cursor.document, document);
        assert_eq!(cursor.kind, RendererViewportCursorKind::Text);
        Ok(())
    }

    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    #[tokio::test]
    async fn default_host_loads_h264_video_from_http() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/", listener.local_addr()?);
        let server = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let mut request = BufReader::new(socket);
                let Ok((path, _)) = read_http_request(&mut request).await else {
                    continue;
                };
                let (mime, body): (&str, &[u8]) = if path == "/clip.mp4" {
                    (
                        "video/mp4",
                        include_bytes!("../../../engine/paint/aries-video/tests/fixtures/primary-colors.mp4"),
                    )
                } else {
                    (
                        "text/html",
                        br#"<video src="/clip.mp4" onloadeddata="document.title = String(this.videoWidth)"></video>"#,
                    )
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let mut socket = request.into_inner();
                if socket.write_all(response.as_bytes()).await.is_ok() {
                    let _ = socket.write_all(body).await;
                }
            }
        });
        let (host, _events) = BrowserHost::start(None, None)?;
        let tab = host.open_tab()?;
        navigate(&tab, &url)?;
        let result = wait_for_navigation(&tab, &url, "48").await;
        server.abort();
        result?;
        Ok(())
    }

    #[tokio::test]
    async fn tabs_update_navigation_and_favicons_without_a_viewport() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let mut ico = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(16, 16, image::Rgba([225, 40, 19, 255]))
            .write_to(&mut ico, image::ImageFormat::Ico)?;
        let ico = ico.into_inner();
        tokio::spawn(async move {
            while let Ok((connection, _)) = listener.accept().await {
                let mut connection = BufReader::new(connection);
                let mut request_line = String::new();
                if connection.read_line(&mut request_line).await.unwrap_or(0) == 0 {
                    continue;
                }
                let mut header = String::new();
                while connection.read_line(&mut header).await.unwrap_or(0) > 0 && header != "\r\n" {
                    header.clear();
                }
                let (mime, body): (&str, &[u8]) = match request_line.split_whitespace().nth(1) {
                    Some("/page") => (
                        "text/html",
                        br#"<title>Declared</title><base href="/assets/">
                        <link rel="shortcut ICON" href="logo.svg">
                        <link rel="icon" href="broken.svg">"#,
                    ),
                    Some("/assets/logo.svg") => (
                        "image/svg+xml",
                        br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
                        <rect width="16" height="16" fill="#12a0e0"/></svg>"##,
                    ),
                    Some("/next") => ("text/html", b"<title>Default</title>"),
                    Some("/favicon.ico") => ("image/x-icon", &ico),
                    _ => ("text/html", b"<p>Invalid icon</p>"),
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len(),
                );
                let connection = connection.get_mut();
                if connection.write_all(head.as_bytes()).await.is_ok() {
                    let _ = connection.write_all(body).await;
                }
            }
        });

        let (host, _events) = BrowserHost::start(None, None)?;
        let mut tab = host.open_tab()?;

        for (path, title, pixel) in [
            ("/page", "Declared", [224, 160, 18, 255]),
            ("/next", "Default", [19, 40, 225, 255]),
        ] {
            tab.commands
                .send(TabCommand::Navigate(Some(format!(
                    "http://{address}{path}"
                ))))
                .map_err(|_| anyhow::anyhow!("navigate to {path}"))?;
            if path == "/page" {
                let hidden = tokio::time::timeout(
                    Duration::from_secs(5),
                    tab.state.wait_for(|state| {
                        state
                            .navigation
                            .as_ref()
                            .is_some_and(|nav| nav.title == title)
                    }),
                )
                .await??;
                assert!(hidden.favicon.is_none());
                tab.commands.send(TabCommand::Activity(DocumentActivity::new(false, true)))?;
            }
            let state = tokio::time::timeout(
                Duration::from_secs(10),
                tab.state.wait_for(|state| {
                    state
                        .navigation
                        .as_ref()
                        .is_some_and(|nav| nav.title == title)
                        && state.favicon.is_some()
                }),
            )
            .await
            .with_context(|| format!("wait for {title} favicon"))??;
            let navigation = state.navigation.as_ref().context("tab navigation state")?;
            assert_eq!(navigation.url.path(), path);
            if path == "/next" {
                assert!(navigation.can_go_back);
            }
            assert!(!navigation.can_go_forward);
            assert_eq!(
                &state.favicon.as_ref().unwrap().as_bytes(0).unwrap()[..4],
                &pixel
            );
        }

        tab.commands
            .send(TabCommand::Activity(DocumentActivity::new(false, false)))?;
        tab.commands
            .send(TabCommand::History(-1))
            .map_err(|_| anyhow::anyhow!("go back to the declared icon page"))?;
        let back = tokio::time::timeout(
            Duration::from_secs(5),
            tab.state.wait_for(|state| {
                state.navigation.as_ref().is_some_and(|navigation| {
                    navigation.url.path() == "/page" && navigation.can_go_forward
                })
            }),
        )
        .await??;
        assert!(back.favicon.is_none());
        assert!(tab.viewport.read(|_| ()).is_none());
        drop(back);

        tab.commands
            .send(TabCommand::Navigate(Some(
                "data:text/html,<title>Iconless</title>".to_owned(),
            )))
            .map_err(|_| anyhow::anyhow!("navigate to iconless page"))?;
        let state = tokio::time::timeout(
            Duration::from_secs(5),
            tab.state.wait_for(|state| {
                state
                    .navigation
                    .as_ref()
                    .is_some_and(|nav| nav.title == "Iconless")
            }),
        )
        .await??;
        assert!(state.favicon.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn blank_target_click_adopts_a_separate_tab() -> Result<()> {
        let (host, mut events) = BrowserHost::start(None, None)?;
        let mut opener = host.open_tab()?;
        opener.commands.send(TabCommand::Navigate(Some(
            "data:text/html,<title>Videos</title><style>html{background:red}body{margin:0}a{display:block;width:36px;height:24px}</style><a target=_blank href='about:blank%23video'>Video</a>".into(),
        ))).map_err(|_| anyhow::anyhow!("load opener"))?;
        let original = show_tab(&mut opener, "Videos", 1, [0, 0, 255, 255]).await?;

        click(&opener, 0)?;
        let popup = next_popup(&mut events).await?;
        assert_eq!(popup.url, "about:blank#video");
        assert!(matches!(
            popup.source,
            aries_core::page::RendererPopupActivationSource::Window {
                exposes_opener: false,
                ..
            }
        ));
        let staged_page = popup
            .pending_auxiliary_page
            .as_ref()
            .context("renderer staged the auxiliary Page")?
            .page_reservation()
            .page_id();
        let name = popup
            .browsing_context_name
            .clone()
            .context("popup name cell")?;
        let window = popup.auxiliary_window.clone().context("auxiliary window")?;
        let mut child = host.open_popup(popup)?;
        assert_eq!(child.window_identity.name(), &name);
        assert_eq!(child.window_identity.auxiliary_window(), Some(&window));
        let child_document = show_tab(&mut child, "", 2, [255, 255, 255, 255]).await?;
        assert_eq!(child_document.document.page_id, staged_page);
        assert_eq!(
            child
                .state
                .borrow()
                .navigation
                .as_ref()
                .unwrap()
                .url
                .as_str(),
            "about:blank#video"
        );
        assert_eq!(opener.state.borrow().document, Some(original));
        Ok(())
    }

    #[tokio::test]
    async fn popup_adoption_keeps_the_fragment_set_by_the_opening_script() -> Result<()> {
        let (base, _requests) = popup_fixture().await?;
        let (host, mut events) = BrowserHost::start(None, None)?;
        let mut opener = host.open_tab()?;
        opener
            .commands
            .send(TabCommand::Navigate(Some(format!(
                "{base}/fragment-source"
            ))))
            .map_err(|_| anyhow::anyhow!("load opener"))?;
        show_tab(&mut opener, "Source", 1, [0, 0, 255, 255]).await?;
        click(&opener, 0)?;
        let popup = next_popup(&mut events).await?;
        assert_eq!(popup.url, "about:blank#first");
        let mut child = host.open_popup(popup)?;
        show_tab(&mut child, "", 2, [255, 255, 255, 255]).await?;
        assert_eq!(
            child
                .state
                .borrow()
                .navigation
                .as_ref()
                .unwrap()
                .url
                .as_str(),
            "about:blank#second"
        );
        Ok(())
    }

    const SOURCE_PAGE: &str = r#"<!doctype html><title>Source</title><base href="/base/">
        <style>html{background:red}body{margin:0}a{display:block;width:36px;height:24px}</style>
        <a id="open" href="/redirect" target="_blank" referrerpolicy="origin">Open</a>
        <script>
        if (location.pathname === "/background-source") {
            fetch("/background-cookies").then(() => document.title = "Cookies ready");
        } else if (location.pathname === "/fragment-source") {
            document.getElementById("open").onclick = event => {
                event.preventDefault();
                const child = window.open("about:blank#first", "child");
                child.location.hash = "second";
            };
        } else if (location.pathname === "/event-source") {
            let step = 0;
            let report;
            const link = document.getElementById("open");
            link.target = "report";
            link.rel = "opener";
            link.onclick = event => {
                switch (step++) {
                    case 0:
                        event.preventDefault();
                        report = window.open("/navigation-events", "report");
                        break;
                    case 1:
                        event.preventDefault();
                        window.open("/cancel", "report");
                        break;
                    case 2:
                        link.href = "/navigation-events#details";
                        break;
                    default:
                        link.href = "/intercept";
                        if (report.location.hash) {
                            event.preventDefault();
                            document.title = "Fragment unexpectedly committed";
                        }
                }
            };
        } else if (location.pathname === "/source") {
            let step = 0;
            let report;
            document.getElementById("open").onclick = event => {
                event.preventDefault();
                if (step++ === 0) {
                    report = window.open("/obsolete", "report");
                    report.bootstrapToken = "retained";
                    report.location.href = "/report";
                } else if (step === 2) {
                    const url = new URL("/reused", location.href);
                    url.hostname = "localhost";
                    window.open(url.href, "report");
                } else {
                    window.open("about:blank", "report");
                    const timer = setInterval(() => {
                        try {
                            if (report.location.href === "about:blank") {
                                document.title = report.document.baseURI;
                                clearInterval(timer);
                            }
                        } catch (error) {
                            document.title = String(error);
                        }
                    }, 10);
                }
            };
        }
        </script>"#;

    const POPUP_NAVIGATION_EVENTS: &str = r##"<!doctype html><title>Navigation events</title>
        <script>
        navigation.addEventListener("navigate", event => {
            const { pathname: path, hash } = new URL(event.destination.url);
            if (path === "/cancel") {
                event.preventDefault();
                opener.document.title = event.defaultPrevented && event.sourceElement === null
                    ? "Popup navigation canceled" : "Unexpected window.open event";
            } else if (hash === "#details") {
                if (event.userInitiated && event.destination.sameDocument && event.hashChange
                    && event.sourceElement === opener.document.getElementById("open")) {
                    event.preventDefault();
                }
                opener.document.title = event.defaultPrevented
                    ? "Popup fragment navigation canceled" : "Unexpected fragment event";
            } else if (path === "/intercept") {
                event.intercept({handler() {
                    document.title = event.sourceElement === opener.document.getElementById("open")
                        && event.userInitiated ? "Popup navigation intercepted" : "Unexpected link event";
                    opener.document.title = document.title;
                }});
            }
        });
        </script>"##;

    struct PopupFixtureRequest {
        path: String,
        referrer: Option<String>,
        cookie: Option<String>,
    }

    async fn popup_fixture() -> Result<(String, mpsc::UnboundedReceiver<PopupFixtureRequest>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let (requests_tx, requests_rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let requests = requests_tx.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(socket);
                    let mut line = String::new();
                    reader.read_line(&mut line).await?;
                    let path = line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .to_owned();
                    let mut referrer = None;
                    let mut cookie = None;
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).await? == 0 || line.trim().is_empty() {
                            break;
                        }
                        if let Some((name, value)) = line.split_once(':') {
                            if name.eq_ignore_ascii_case("referer") {
                                referrer = Some(value.trim().to_owned());
                            } else if name.eq_ignore_ascii_case("cookie") {
                                cookie = Some(value.trim().to_owned());
                            }
                        }
                    }
                    let (status, headers, body) = match path.as_str() {
                        "/source" | "/fragment-source" | "/event-source" | "/background-source" => {
                            ("200 OK", "", SOURCE_PAGE)
                        }
                        "/background-cookies" => (
                            "200 OK",
                            concat!(
                                "Set-Cookie: strict=fixture; Path=/; HttpOnly; SameSite=Strict\r\n",
                                "Set-Cookie: lax=fixture; Path=/; HttpOnly; SameSite=Lax\r\n",
                                "Set-Cookie: partitioned=fixture; Path=/; Secure; SameSite=None; Partitioned\r\n",
                            ),
                            "",
                        ),
                        "/navigation-events" => ("200 OK", "", POPUP_NAVIGATION_EVENTS),
                        "/report" => (
                            "200 OK",
                            "",
                            r#"<script>
                            window.addEventListener("load", () => {
                                document.title = (window.bootstrapToken ?? "missing") + "|" + document.referrer;
                            }, {once: true});
                            </script>"#,
                        ),
                        "/reused" => (
                            "200 OK",
                            "",
                            "<script>document.title = 'Reused report|' + document.referrer; navigation.addEventListener('navigate', event => event.preventDefault());</script>",
                        ),
                        "/redirect" => (
                            "302 Found",
                            "Location: /background-report\r\nReferrer-Policy: no-referrer\r\n",
                            "",
                        ),
                        "/background-report" => (
                            "200 OK",
                            "",
                            "<title>Background report</title><script>setTimeout(() => {location.hash = 'done'; document.title = 'Background ready|' + document.referrer;}, 0);</script>",
                        ),
                        _ => ("404 Not Found", "", ""),
                    };
                    let _ = requests.send(PopupFixtureRequest {
                        path,
                        referrer,
                        cookie,
                    });
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
                        body.len()
                    );
                    reader.into_inner().write_all(response.as_bytes()).await
                });
            }
        });
        Ok((base, requests_rx))
    }

    #[tokio::test]
    async fn popup_navigations_preserve_source_and_initial_window() -> Result<()> {
        let (base, mut requests) = popup_fixture().await?;
        let (host, mut events) = BrowserHost::start(None, None)?;
        let source = format!("{base}/source");
        let mut opener = host.open_tab()?;
        opener
            .commands
            .send(TabCommand::Navigate(Some(source.clone())))
            .map_err(|_| anyhow::anyhow!("load popup source"))?;
        show_tab(&mut opener, "Source", 1, [0, 0, 255, 255]).await?;
        click(&opener, 0)?;
        let popup = next_popup(&mut events).await?;
        assert_eq!(popup.url, format!("{base}/obsolete"));
        let report = host.open_popup(popup)?;
        let first_document = wait_for_navigation(
            &report,
            &format!("{base}/report"),
            &format!("retained|{source}"),
        )
        .await?;
        click(&opener, 0)?;
        let reuse = next_popup(&mut events).await?;
        assert!(reuse.pending_auxiliary_page.is_none());
        assert_eq!(
            reuse.browsing_context_name.as_ref(),
            Some(report.window_identity.name())
        );
        let reused_url = format!("{}/reused", base.replace("127.0.0.1", "localhost"));
        let reused_document =
            wait_for_navigation(&report, &reused_url, &format!("Reused report|{base}/")).await?;
        assert_ne!(first_document, reused_document);
        click(&opener, 0)?;
        let blank = next_popup(&mut events).await?;
        assert!(blank.pending_auxiliary_page.is_none());
        assert_eq!(blank.url, "about:blank");
        let blank_document = wait_for_navigation(&report, "about:blank", "").await?;
        assert_ne!(blank_document, reused_document);
        wait_for_navigation(&opener, &source, &format!("{base}/base/")).await?;
        let mut visited = Vec::new();
        while let Ok(PopupFixtureRequest { path, referrer, .. }) = requests.try_recv() {
            assert_ne!(
                path, "/obsolete",
                "a newer Location assignment superseded this URL"
            );
            let expected_referrer = match path.as_str() {
                "/report" => source.clone(),
                "/reused" => format!("{base}/"),
                _ => continue,
            };
            assert_eq!(referrer.as_deref(), Some(expected_referrer.as_str()));
            visited.push(path);
        }
        assert_eq!(visited, ["/report", "/reused"]);
        Ok(())
    }

    #[tokio::test]
    async fn reused_popup_applies_navigation_event_cancellation_and_interception() -> Result<()> {
        let (base, mut requests) = popup_fixture().await?;
        let (host, mut events) = BrowserHost::start(None, None)?;
        let source = format!("{base}/event-source");
        let mut opener = host.open_tab()?;
        opener
            .commands
            .send(TabCommand::Navigate(Some(source.clone())))
            .map_err(|_| anyhow::anyhow!("load popup navigation event source"))?;
        show_tab(&mut opener, "Source", 1, [0, 0, 255, 255]).await?;
        click(&opener, 0)?;
        let report = host.open_popup(next_popup(&mut events).await?)?;
        let report_url = format!("{base}/navigation-events");
        let document = wait_for_navigation(&report, &report_url, "Navigation events").await?;

        click(&opener, 0)?;
        let canceled = next_popup(&mut events).await?;
        assert_eq!(canceled.url, format!("{base}/cancel"));
        assert!(canceled.pending_auxiliary_page.is_none());
        wait_for_navigation(&opener, &source, "Popup navigation canceled").await?;
        assert_eq!(
            wait_for_navigation(&report, &report_url, "Navigation events").await?,
            document,
        );

        click(&opener, 0)?;
        let fragment = next_popup(&mut events).await?;
        assert_eq!(fragment.url, format!("{report_url}#details"));
        assert!(fragment.pending_auxiliary_page.is_none());
        wait_for_navigation(&opener, &source, "Popup fragment navigation canceled").await?;
        assert_eq!(
            wait_for_navigation(&report, &report_url, "Navigation events").await?,
            document,
        );

        click(&opener, 0)?;
        let intercepted = next_popup(&mut events).await?;
        assert_eq!(intercepted.url, format!("{base}/intercept"));
        assert!(intercepted.pending_auxiliary_page.is_none());
        assert_eq!(
            intercepted.disposition,
            aries_core::page::RendererPopupDisposition::Foreground,
        );
        wait_for_navigation(&opener, &source, "Popup navigation intercepted").await?;
        // The browser selects the reused tab after a foreground activation.
        report
            .commands
            .send(TabCommand::Activity(DocumentActivity::new(true, true)))
            .map_err(|_| anyhow::anyhow!("activate the reused popup"))?;
        assert_eq!(
            wait_for_navigation(&report, &intercepted.url, "Popup navigation intercepted").await?,
            document,
        );
        while let Ok(PopupFixtureRequest { path, .. }) = requests.try_recv() {
            assert!(!matches!(path.as_str(), "/cancel" | "/intercept"), "{path}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn background_popup_updates_metadata_through_redirect_and_script() -> Result<()> {
        let (base, mut requests) = popup_fixture().await?;
        let profile = tempfile::tempdir()?;
        let (host, mut events) = BrowserHost::start(Some(profile.path().to_path_buf()), None)?;
        let mut opener = host.open_tab()?;
        opener
            .commands
            .send(TabCommand::Navigate(Some(format!(
                "{base}/background-source"
            ))))
            .map_err(|_| anyhow::anyhow!("load background popup source"))?;
        show_tab(&mut opener, "Cookies ready", 1, [0, 0, 255, 255]).await?;
        let new_tab_modifier = if cfg!(target_os = "macos") {
            0b100
        } else {
            0b010
        };
        click(&opener, new_tab_modifier)?;
        let popup = next_popup(&mut events).await?;
        assert_eq!(
            popup.disposition,
            aries_core::page::RendererPopupDisposition::Background
        );
        let report = host.open_popup(popup)?;
        wait_for_navigation(
            &report,
            &format!("{base}/background-report#done"),
            "Background ready|",
        )
        .await?;
        assert!(report.viewport.read(|_| ()).is_none());
        let mut visited = Vec::new();
        let expected_referrer = format!("{base}/");
        while let Ok(PopupFixtureRequest {
            path,
            referrer,
            cookie,
        }) = requests.try_recv()
        {
            let expected = match path.as_str() {
                "/redirect" => Some(expected_referrer.as_str()),
                "/background-report" => None,
                _ => continue,
            };
            assert_eq!(referrer.as_deref(), expected, "{path}");
            let mut cookies = cookie
                .as_deref()
                .unwrap_or_default()
                .split(';')
                .map(str::trim)
                .collect::<Vec<_>>();
            cookies.sort_unstable();
            assert_eq!(
                cookies,
                ["lax=fixture", "partitioned=fixture", "strict=fixture"],
                "{path}",
            );
            visited.push(path);
        }
        assert_eq!(visited, ["/redirect", "/background-report"]);
        Ok(())
    }
}
