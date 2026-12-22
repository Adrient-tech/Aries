//! Renderer processes: one child process per tab and site, running the
//! current in-process page runtime. This file holds the pieces that do not
//! depend on the engine:
//!
//! - the message protocol between the browser and a renderer (`RendererRequest`,
//!   `RendererEvent`), kept small and made of plain values;
//! - [`FrameSet`], used inside the renderer: three memfd slots the engine
//!   rasterizes into directly, so a frame is never copied;
//! - [`RendererProcess`], the browser's handle: spawns the child, reads its
//!   events, maps the frame slots read-only and lends frames out.
//!
//! Slot ownership: the renderer paints only into slots the browser is not
//! holding. Every `Frame` event lends one slot to the browser, which sends
//! `ReleaseFrame` when it no longer shows it.
//!
//! The engine side of the child lives in `browser/aries/src/host.rs`.

use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use aries_ipc::{Bytes, Channel, DecodeError, Decoder, Encoder, IpcError, SharedBuffer, Wire};

use crate::spawn::{HelperProcess, spawn_helper};

/// Frame slots per set: one on screen, one in flight, one being painted.
pub const FRAME_SLOTS: u32 = 3;
const MAX_DIMENSION: u32 = 16_384;
const MAX_SLOT_BYTES: usize = 1 << 30;
const MAX_BANDS: usize = 4096;
const MAX_EDITOR_TEXT: usize = 1 << 20;
const MAX_MARK_RECTS: usize = 4096;

/// Window and screen geometry, the plain fields of `ViewportSurface`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SurfaceWire {
    pub inner_width: u32,
    pub inner_height: u32,
    pub outer_width: u32,
    pub outer_height: u32,
    pub device_pixel_ratio: f64,
    pub screen_width: u32,
    pub screen_height: u32,
    pub screen_avail_width: u32,
    pub screen_avail_height: u32,
    pub window_x: i32,
    pub window_y: i32,
}

impl Wire for SurfaceWire {
    fn encode(&self, out: &mut Encoder) {
        out.u32(self.inner_width)
            .u32(self.inner_height)
            .u32(self.outer_width)
            .u32(self.outer_height)
            .f64(self.device_pixel_ratio)
            .u32(self.screen_width)
            .u32(self.screen_height)
            .u32(self.screen_avail_width)
            .u32(self.screen_avail_height)
            .i32(self.window_x)
            .i32(self.window_y);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            inner_width: input.u32()?,
            inner_height: input.u32()?,
            outer_width: input.u32()?,
            outer_height: input.u32()?,
            device_pixel_ratio: input.f64()?,
            screen_width: input.u32()?,
            screen_height: input.u32()?,
            screen_avail_width: input.u32()?,
            screen_avail_height: input.u32()?,
            window_x: input.i32()?,
            window_y: input.i32()?,
        })
    }
}

/// A small icon in BGRA, as the window wants it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaviconWire {
    pub width: u32,
    pub height: u32,
    pub bgra: Bytes,
}

/// Largest icon side accepted from a renderer.
pub const MAX_FAVICON_SIDE: u32 = 64;

impl Wire for FaviconWire {
    fn encode(&self, out: &mut Encoder) {
        out.u32(self.width).u32(self.height);
        self.bgra.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            width: input.u32()?,
            height: input.u32()?,
            bgra: input.get()?,
        })
    }
}

/// One file dropped on the page. The browser reads it; the renderer has no
/// access to the user's files.
#[derive(Debug, Clone, PartialEq)]
pub struct DropFileWire {
    pub name: String,
    pub mime_type: String,
    pub last_modified: f64,
    pub bytes: Bytes,
}

impl Wire for DropFileWire {
    fn encode(&self, out: &mut Encoder) {
        out.str(&self.name).str(&self.mime_type).f64(self.last_modified);
        self.bytes.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            name: input.string()?,
            mime_type: input.string()?,
            last_modified: input.f64()?,
            bytes: input.get()?,
        })
    }
}

/// A `[x, y, width, height]` rectangle in CSS pixels.
pub type RectWire = [f32; 4];

fn put_rect(out: &mut Encoder, rect: &RectWire) {
    for value in rect {
        out.f64(f64::from(*value));
    }
}

fn get_rect(input: &mut Decoder<'_>) -> Result<RectWire, DecodeError> {
    let mut rect = [0f32; 4];
    for value in &mut rect {
        *value = input.f64()? as f32;
    }
    Ok(rect)
}

fn put_range(out: &mut Encoder, range: &(u64, u64)) {
    out.u64(range.0).u64(range.1);
}

fn get_range(input: &mut Decoder<'_>) -> Result<(u64, u64), DecodeError> {
    Ok((input.u64()?, input.u64()?))
}

fn put_opt_range(out: &mut Encoder, range: &Option<(u64, u64)>) {
    match range {
        None => {
            out.u8(0);
        }
        Some(range) => {
            out.u8(1);
            put_range(out, range);
        }
    }
}

fn get_opt_range(input: &mut Decoder<'_>) -> Result<Option<(u64, u64)>, DecodeError> {
    match input.u8()? {
        0 => Ok(None),
        1 => Ok(Some(get_range(input)?)),
        other => Err(DecodeError::BadTag(other)),
    }
}

/// The focused text control (caret, selection, IME composition), the plain
/// fields of `RendererViewportEditor`. Offsets are UTF-8 byte offsets.
#[derive(Debug, Clone, PartialEq)]
pub struct EditorWire {
    pub target: u32,
    pub revision: u64,
    pub text: String,
    pub password: bool,
    pub text_start: u64,
    pub selection: (u64, u64),
    pub reversed: bool,
    pub marked: Option<(u64, u64)>,
    pub caret_rect: Option<RectWire>,
    pub mark_rects: Vec<(u64, RectWire)>,
}

impl Wire for EditorWire {
    fn encode(&self, out: &mut Encoder) {
        out.u32(self.target).u64(self.revision).str(&self.text).bool(self.password).u64(self.text_start);
        put_range(out, &self.selection);
        out.bool(self.reversed);
        put_opt_range(out, &self.marked);
        match &self.caret_rect {
            None => {
                out.u8(0);
            }
            Some(rect) => {
                out.u8(1);
                put_rect(out, rect);
            }
        }
        out.u32(self.mark_rects.len() as u32);
        for (offset, rect) in &self.mark_rects {
            out.u64(*offset);
            put_rect(out, rect);
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        let target = input.u32()?;
        let revision = input.u64()?;
        let text = input.string()?;
        let password = input.bool()?;
        let text_start = input.u64()?;
        let selection = get_range(input)?;
        let reversed = input.bool()?;
        let marked = get_opt_range(input)?;
        let caret_rect = match input.u8()? {
            0 => None,
            1 => Some(get_rect(input)?),
            other => return Err(DecodeError::BadTag(other)),
        };
        let count = input.u32()? as usize;
        if count > input.remaining() / 40 + 1 || count > MAX_MARK_RECTS {
            return Err(DecodeError::TooLong);
        }
        let mut mark_rects = Vec::with_capacity(count);
        for _ in 0..count {
            mark_rects.push((input.u64()?, get_rect(input)?));
        }
        Ok(Self { target, revision, text, password, text_start, selection, reversed, marked, caret_rect, mark_rects })
    }
}

impl EditorWire {
    /// Offsets inside the text and finite rectangles: what the window may rely on.
    pub fn is_valid(&self) -> bool {
        let len = self.text.len() as u64;
        let in_text = |range: &(u64, u64)| range.0 <= range.1 && range.1 <= len;
        let finite = |rect: &RectWire| rect.iter().all(|value| value.is_finite());
        self.text.len() <= MAX_EDITOR_TEXT
            && in_text(&self.selection)
            && self.marked.as_ref().is_none_or(in_text)
            && self.caret_rect.as_ref().is_none_or(finite)
            && self.mark_rects.iter().all(|(offset, rect)| *offset <= len && finite(rect))
    }
}

/// `RendererViewportEditAction` on the wire.
#[derive(Debug, Clone, PartialEq)]
pub enum EditActionWire {
    Compose { range: Option<(u64, u64)>, text: String, selection: Option<(u64, u64)> },
    Commit { range: Option<(u64, u64)>, text: String },
    Paste { text: String },
    Finish,
    Cancel,
}

impl Wire for EditActionWire {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Compose { range, text, selection } => {
                out.u8(0);
                put_opt_range(out, range);
                out.str(text);
                put_opt_range(out, selection);
            }
            Self::Commit { range, text } => {
                out.u8(1);
                put_opt_range(out, range);
                out.str(text);
            }
            Self::Paste { text } => {
                out.u8(2).str(text);
            }
            Self::Finish => {
                out.u8(3);
            }
            Self::Cancel => {
                out.u8(4);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Compose { range: get_opt_range(input)?, text: input.string()?, selection: get_opt_range(input)? },
            1 => Self::Commit { range: get_opt_range(input)?, text: input.string()? },
            2 => Self::Paste { text: input.string()? },
            3 => Self::Finish,
            4 => Self::Cancel,
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

/// Browser to renderer. Inputs carry no document identity: the renderer
/// stamps them with the document it is showing.
#[derive(Debug, Clone, PartialEq)]
pub enum RendererRequest {
    Navigate { url: Option<String> },
    History { delta: i64 },
    Stop,
    Viewport { surface: SurfaceWire, revision: u64, pointer: Option<(f64, f64)> },
    Activity { focused: bool, visible: bool },
    Pointer { event: String, position: (f64, f64), button: i32, buttons: i32, click_count: i32, modifiers: u8 },
    /// `phase`: 0 unspecified, 1 started, 2 moved, 3 ended, 4 cancelled.
    Wheel { position: (f64, f64), buttons: i32, delta: (f64, f64), modifiers: u8, phase: u8, precise: bool },
    Key { event: String, key: String, code: String, text: Option<String>, modifiers: u8, repeat: bool },
    InsertText { text: String },
    Evaluate { id: u64, script: String },
    DisplayTick { revision: u64 },
    Shutdown,
    PointerPosition { position: Option<(f64, f64)> },
    CancelPointer,
    DropFiles { position: (f64, f64), modifiers: u8, files: Vec<DropFileWire> },
    /// The browser no longer shows frame slot `slot` of set `set`.
    ReleaseFrame { set: u32, slot: u32 },
    /// An IME or editing action on the focused text control.
    Edit { target: u32, revision: u64, sequence: u64, previous: Option<u64>, action: EditActionWire },
    /// The browser closed this tab.
    CloseTab,
    /// A cross-process window message for this tab's page (JSON text, see
    /// `browser/aries/src/remote_window.rs`).
    RemoteWindowDeliver { json: String },
    /// The answer to a `PermissionAsk` event (`allow` false also covers a prompt nobody could show).
    PermissionAnswer { id: u64, allow: bool },
    /// All cookies of the profile (a list of cookies, see `aries-cookie-jar`),
    /// sent to a renderer right after it starts.
    CookieSnapshot { bytes: Bytes },
    /// One cookie change made by another process or by the browser (the
    /// cookie hub relays every change to every renderer).
    CookieChange { bytes: Bytes },
    /// Page-level commands (wave 4): the color scheme of the window
    /// (`0` system, `1` light, `2` dark); applied without a reload.
    ColorScheme { scheme: u8 },
    /// Permission decisions saved by the person, as `(origin, (permission, setting))`
    /// pairs with setting `granted` or `denied` (`aries-core` permission overrides).
    PermissionOverrides { entries: Vec<(String, (String, String))> },
    /// Render the page to a PNG (`id` comes back in `Captured`). `full_page`
    /// captures the whole document instead of the viewport.
    Capture { id: u64, full_page: bool },
    /// The person paused (0), resumed (1) or cancelled (2) download `id` of this process.
    DownloadControl { id: u64, action: u8 },
    /// A compositor message (`aries_compositor::protocol::ToRenderer`, bytes
    /// as that type writes them): a tile to raster, a scroll offset the
    /// compositor applied, an animation event.
    Compositor { bytes: Bytes },
    /// Site data manager: list the origins this process keeps site storage
    /// for (localStorage, sessionStorage, IndexedDB, Cache Storage, service
    /// workers). Answered with `SiteStorage { id, .. }`.
    SiteStorageList { id: u64 },
    /// Site data manager: delete the site storage of these origins. Answered
    /// with `SiteStorage { id, origins: [] }` when done.
    SiteStorageClear { id: u64, origins: Vec<String> },
    /// The answer to `DeviceChoose`: the key of the device the person picked,
    /// `None` when they cancelled.
    DeviceChosen { id: u64, key: Option<String> },
    /// DevTools: one message of a V8 inspector session of this tab's page.
    /// `action` is `INSPECTOR_ATTACH` (opens session `session`),
    /// `INSPECTOR_DISPATCH` (`text` is one protocol command) or
    /// `INSPECTOR_DETACH`. Answers and notifications come back as
    /// `RendererEvent::Inspector`.
    Inspector { session: String, action: u8, text: String },
    /// DevTools device emulation for this tab: a JSON object with the optional
    /// members `metrics`, `userAgent`, `touch` and `media`. `{}` ends it.
    Emulation { json: String },
    /// Print this tab's page with the settings of the print dialog (`json`,
    /// the browser's print settings). Answered with `Printed { id, .. }`.
    Print { id: u64, json: String },
    /// DevTools: a `DOMDebugger` request the page answers itself (event
    /// listener and XHR breakpoints, listing event listeners): a JSON object
    /// with the member `op`. Answered with `RendererEvent::EvalResult { id, .. }`.
    DomDebugger { id: u64, json: String },
    /// The answer to `RendererEvent::Fullscreen { enter: true, .. }`: the
    /// window is fullscreen (`ok`) or refused.
    FullscreenDone { request: u64, ok: bool },
    /// The window left fullscreen by itself (Esc, F11, window manager).
    FullscreenExited,
}

impl Wire for RendererRequest {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Navigate { url } => {
                out.u8(0);
                url.encode(out);
            }
            Self::History { delta } => {
                out.u8(1).i64(*delta);
            }
            Self::Stop => {
                out.u8(2);
            }
            Self::Viewport { surface, revision, pointer } => {
                out.u8(3);
                surface.encode(out);
                out.u64(*revision);
                pointer.encode(out);
            }
            Self::Activity { focused, visible } => {
                out.u8(4).bool(*focused).bool(*visible);
            }
            Self::Pointer { event, position, button, buttons, click_count, modifiers } => {
                out.u8(5).str(event);
                position.encode(out);
                out.i32(*button).i32(*buttons).i32(*click_count).u8(*modifiers);
            }
            Self::Wheel { position, buttons, delta, modifiers, phase, precise } => {
                out.u8(6);
                position.encode(out);
                out.i32(*buttons);
                delta.encode(out);
                out.u8(*modifiers).u8(*phase).bool(*precise);
            }
            Self::Key { event, key, code, text, modifiers, repeat } => {
                out.u8(7).str(event).str(key).str(code);
                text.encode(out);
                out.u8(*modifiers).bool(*repeat);
            }
            Self::InsertText { text } => {
                out.u8(8).str(text);
            }
            Self::Evaluate { id, script } => {
                out.u8(9).u64(*id).str(script);
            }
            Self::DisplayTick { revision } => {
                out.u8(10).u64(*revision);
            }
            Self::Shutdown => {
                out.u8(11);
            }
            Self::PointerPosition { position } => {
                out.u8(12);
                position.encode(out);
            }
            Self::CancelPointer => {
                out.u8(13);
            }
            Self::DropFiles { position, modifiers, files } => {
                out.u8(14);
                position.encode(out);
                out.u8(*modifiers);
                files.encode(out);
            }
            Self::ReleaseFrame { set, slot } => {
                out.u8(15).u32(*set).u32(*slot);
            }
            Self::Edit { target, revision, sequence, previous, action } => {
                out.u8(16).u32(*target).u64(*revision).u64(*sequence);
                previous.encode(out);
                action.encode(out);
            }
            Self::CloseTab => {
                out.u8(17);
            }
            Self::RemoteWindowDeliver { json } => {
                out.u8(18).str(json);
            }
            Self::PermissionAnswer { id, allow } => {
                out.u8(19).u64(*id).bool(*allow);
            }
            Self::CookieSnapshot { bytes } => {
                out.u8(20);
                bytes.encode(out);
            }
            Self::CookieChange { bytes } => {
                out.u8(21);
                bytes.encode(out);
            }
            Self::ColorScheme { scheme } => {
                out.u8(22).u8(*scheme);
            }
            Self::PermissionOverrides { entries } => {
                out.u8(23);
                entries.encode(out);
            }
            Self::Capture { id, full_page } => {
                out.u8(24).u64(*id).bool(*full_page);
            }
            Self::DownloadControl { id, action } => {
                out.u8(25).u64(*id).u8(*action);
            }
            Self::Compositor { bytes } => {
                out.u8(26);
                bytes.encode(out);
            }
            Self::SiteStorageList { id } => {
                out.u8(27).u64(*id);
            }
            Self::SiteStorageClear { id, origins } => {
                out.u8(28).u64(*id);
                origins.encode(out);
            }
            Self::DeviceChosen { id, key } => {
                out.u8(29).u64(*id);
                key.encode(out);
            }
            Self::Inspector { session, action, text } => {
                out.u8(30).str(session).u8(*action).str(text);
            }
            Self::Emulation { json } => {
                out.u8(31).str(json);
            }
            Self::Print { id, json } => {
                out.u8(32).u64(*id).str(json);
            }
            Self::DomDebugger { id, json } => {
                out.u8(33).u64(*id).str(json);
            }
            Self::FullscreenDone { request, ok } => {
                out.u8(34).u64(*request).bool(*ok);
            }
            Self::FullscreenExited => {
                out.u8(35);
            }
        }
    }

    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Navigate { url: input.get()? },
            1 => Self::History { delta: input.i64()? },
            2 => Self::Stop,
            3 => Self::Viewport { surface: input.get()?, revision: input.u64()?, pointer: input.get()? },
            4 => Self::Activity { focused: input.bool()?, visible: input.bool()? },
            5 => Self::Pointer {
                event: input.string()?,
                position: input.get()?,
                button: input.i32()?,
                buttons: input.i32()?,
                click_count: input.i32()?,
                modifiers: input.u8()?,
            },
            6 => Self::Wheel {
                position: input.get()?,
                buttons: input.i32()?,
                delta: input.get()?,
                modifiers: input.u8()?,
                phase: input.u8()?,
                precise: input.bool()?,
            },
            7 => Self::Key {
                event: input.string()?,
                key: input.string()?,
                code: input.string()?,
                text: input.get()?,
                modifiers: input.u8()?,
                repeat: input.bool()?,
            },
            8 => Self::InsertText { text: input.string()? },
            9 => Self::Evaluate { id: input.u64()?, script: input.string()? },
            10 => Self::DisplayTick { revision: input.u64()? },
            11 => Self::Shutdown,
            12 => Self::PointerPosition { position: input.get()? },
            13 => Self::CancelPointer,
            14 => Self::DropFiles { position: input.get()?, modifiers: input.u8()?, files: input.get()? },
            15 => Self::ReleaseFrame { set: input.u32()?, slot: input.u32()? },
            16 => Self::Edit {
                target: input.u32()?,
                revision: input.u64()?,
                sequence: input.u64()?,
                previous: input.get()?,
                action: input.get()?,
            },
            17 => Self::CloseTab,
            18 => Self::RemoteWindowDeliver { json: input.string()? },
            19 => Self::PermissionAnswer { id: input.u64()?, allow: input.bool()? },
            20 => Self::CookieSnapshot { bytes: input.get()? },
            21 => Self::CookieChange { bytes: input.get()? },
            22 => Self::ColorScheme { scheme: input.u8()? },
            23 => Self::PermissionOverrides { entries: input.get()? },
            24 => Self::Capture { id: input.u64()?, full_page: input.bool()? },
            25 => Self::DownloadControl { id: input.u64()?, action: input.u8()? },
            26 => Self::Compositor { bytes: input.get()? },
            27 => Self::SiteStorageList { id: input.u64()? },
            28 => Self::SiteStorageClear { id: input.u64()?, origins: input.get()? },
            29 => Self::DeviceChosen { id: input.u64()?, key: input.get()? },
            30 => Self::Inspector { session: input.string()?, action: input.u8()?, text: input.string()? },
            31 => Self::Emulation { json: input.string()? },
            32 => Self::Print { id: input.u64()?, json: input.string()? },
            33 => Self::DomDebugger { id: input.u64()?, json: input.string()? },
            34 => Self::FullscreenDone { request: input.u64()?, ok: input.bool()? },
            35 => Self::FullscreenExited,
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

/// What the browser needs to show for a tab, as reported by its renderer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StateWire {
    pub url: Option<String>,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub loading: bool,
    pub pending_url: Option<String>,
    pub error: Option<String>,
    /// Counts up each time the renderer shows a new document.
    pub document: u64,
    /// The focused text control, when the page has focus.
    pub editor: Option<EditorWire>,
    /// Sequence of the last `Edit` request the renderer finished.
    pub editor_ack: Option<u64>,
}

impl Wire for StateWire {
    fn encode(&self, out: &mut Encoder) {
        self.url.encode(out);
        out.str(&self.title).bool(self.can_go_back).bool(self.can_go_forward).bool(self.loading);
        self.pending_url.encode(out);
        self.error.encode(out);
        out.u64(self.document);
        self.editor.encode(out);
        self.editor_ack.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            url: input.get()?,
            title: input.string()?,
            can_go_back: input.bool()?,
            can_go_forward: input.bool()?,
            loading: input.bool()?,
            pending_url: input.get()?,
            error: input.get()?,
            document: input.u64()?,
            editor: input.get()?,
            editor_ack: input.get()?,
        })
    }
}

/// Renderer to browser.
#[derive(Debug, Clone, PartialEq)]
pub enum RendererEvent {
    /// The renderer's engine is up and takes requests.
    Ready,
    State(StateWire),
    /// A new set of frame slots: `slots` memfd descriptors travel with this
    /// message, each `slot_bytes` long, BGRA rows of `width * 4` bytes.
    FrameBuffer { set: u32, width: u32, height: u32, slot_bytes: u64, slots: u32 },
    /// Slot `slot` of set `set` holds a finished frame and is lent to the browser.
    Frame {
        set: u32,
        slot: u32,
        sequence: u64,
        viewport_revision: u64,
        document: u64,
        scroll_offset: (f64, f64),
        scroll_range: Option<(f64, f64)>,
        band_versions: Vec<u64>,
    },
    EvalResult { id: u64, ok: bool, text: String },
    /// The page asked for a new tab (`window.open`, `target=_blank`). Only the
    /// address crosses over: the opener link is not kept.
    Popup { url: String, background: bool },
    /// A download finished into `path` inside the renderer's staging folder.
    /// The browser checks the path before it touches the file.
    Download { id: u64, name: String, source: String, path: String },
    /// The page icon changed (`None` clears it).
    Favicon { icon: Option<FaviconWire> },
    /// The renderer wants a display tick for this viewport revision.
    TickRequest { request: Option<u64> },
    /// The mouse cursor shape (`CursorKind` as its `u8` value), `None` for none.
    Cursor { kind: Option<u8>, document: u64, viewport_revision: u64 },
    /// A page opened a popup that stays in this process (so `window.opener`
    /// works). The envelope's tab number is the new tab.
    /// `tab` must equal the envelope's tab number.
    /// `link` is the window link id the opener's page chose for this popup
    /// (an unnamed `window.open`), empty when it chose none; `name` is the
    /// popup's browsing context name, empty for an unnamed one. The browser's
    /// window router uses both to give the popup a link so it can later move
    /// to another renderer process behind its opener's window object.
    PopupOpened { tab: u32, background: bool, link: String, name: String },
    /// The page closed its own tab (`window.close()` of a popup).
    Closed,
    /// The page asked for its tab to come to the front (a named `window.open`).
    Activate,
    /// Messages from the page's cross-process window stand-ins (a JSON array).
    RemoteWindow { json: String },
    /// The page needs a permission only the person can give (camera, microphone,
    /// location, notifications, clipboard, devices). `kinds` are the `PERMISSION_*`
    /// codes. The browser decides, from its saved decisions or a prompt, and
    /// answers with `PermissionAnswer`. The origin must belong to the
    /// renderer's site; the browser checks that.
    PermissionAsk { id: u64, origin: String, kinds: Vec<u8> },
    /// A cookie change made by this renderer's pages or network (one change,
    /// see `aries-cookie-jar`). The browser's cookie hub applies it and relays it.
    CookieChange { bytes: Bytes },
    /// The PNG for a `Capture` request (`None` when the page could not be captured).
    Captured { id: u64, png: Option<Bytes> },
    /// The answer to `Ping`. A renderer whose engine does not answer for a while
    /// is "not responding"; the answer comes from the page's own event loop.
    Pong { id: u64 },
    /// Progress of a download that is still running (`total` 0 = unknown).
    DownloadProgress { id: u64, name: String, source: String, received: u64, total: u64, paused: bool, insecure: bool },
    /// A download ended without a file (cancelled or failed).
    DownloadEnded { id: u64, canceled: bool, message: String },
    /// A compositor message (`aries_compositor::protocol::FromRenderer`, bytes
    /// as that type writes them): a layer tree commit, an animation command, a rastered tile.
    Compositor { bytes: Bytes },
    /// The answer to `SiteStorageList` (the origins) or `SiteStorageClear`
    /// (empty). The envelope's tab number is `PROCESS_TAB`.
    SiteStorage { id: u64, origins: Vec<String> },
    /// A page asked for a USB, HID, serial or Bluetooth device. `kind` is the
    /// chooser's label ("USB device", ...), `candidates` the matching devices
    /// as `(key, (name, detail))`. The browser shows its device chooser and
    /// answers with `DeviceChosen`. The origin must belong to the renderer's site.
    DeviceChoose { id: u64, origin: String, kind: String, candidates: Vec<(String, (String, String))> },
    /// DevTools: one protocol message (an answer or a notification, JSON text)
    /// of inspector session `session`. See `RendererRequest::Inspector`.
    Inspector { session: String, text: String },
    /// The answer to `Print`. `message` is empty on success; `pdf` is the
    /// document (`None` for a preview-only print), `pages` the page count and
    /// `thumbs` the page thumbnails (each: width and height as two
    /// little-endian u32, then RGBA pixels).
    Printed { id: u64, message: String, pdf: Option<Bytes>, pages: u32, thumbs: Vec<Bytes> },
    /// The page called `window.print()`: the browser shows its print dialog.
    PrintRequested,
    /// The Fullscreen API: `enter` asks the window to hide its chrome and fill
    /// the screen (answered with `RendererRequest::FullscreenDone`), `false`
    /// returns it to normal.
    Fullscreen { request: u64, enter: bool },
    /// Made locally when the renderer process ends. Never sent over the wire.
    Exited,
}

/// Permission codes in `RendererEvent::PermissionAsk`.
pub const PERMISSION_CAMERA: u8 = 0;
pub const PERMISSION_MICROPHONE: u8 = 1;
pub const PERMISSION_GEOLOCATION: u8 = 2;
pub const PERMISSION_NOTIFICATIONS: u8 = 3;
pub const PERMISSION_CLIPBOARD_READ: u8 = 4;
pub const PERMISSION_MIDI: u8 = 5;
pub const PERMISSION_SENSORS: u8 = 6;
pub const PERMISSION_DEVICES: u8 = 7;
/// Largest cookie change and page capture accepted from a renderer.
pub const MAX_COOKIE_CHANGE: usize = 64 * 1024;
pub const MAX_CAPTURE_BYTES: usize = 64 * 1024 * 1024;

/// Largest compositor message either side accepts: a layer tree commit or one
/// rastered tile (at most 1024 x 1024 pixels of BGRA).
pub const MAX_COMPOSITOR_MESSAGE: usize = 8 * 1024 * 1024;
/// Largest cookie snapshot sent to a renderer.
pub const MAX_COOKIE_SNAPSHOT: usize = 32 * 1024 * 1024;

/// `RendererRequest::Inspector` actions.
pub const INSPECTOR_ATTACH: u8 = 0;
pub const INSPECTOR_DISPATCH: u8 = 1;
pub const INSPECTOR_DETACH: u8 = 2;
/// Largest DevTools protocol message either side accepts (a CPU profile or a
/// heap snapshot chunk is the biggest) and the longest session name.
pub const MAX_INSPECTOR_MESSAGE: usize = 32 * 1024 * 1024;
pub const MAX_INSPECTOR_SESSION: usize = 64;
/// Largest emulation description sent to a renderer.
pub const MAX_EMULATION_JSON: usize = 16 * 1024;

/// Most permissions one question may carry, and the longest origin.
pub const MAX_PERMISSION_KINDS: usize = 4;
pub const MAX_PERMISSION_ORIGIN: usize = 300;

/// Most origins one `SiteStorage` answer may carry.
pub const MAX_SITE_STORAGE_ORIGINS: usize = 4096;

/// Tab number for messages about the whole renderer process.
pub const PROCESS_TAB: u32 = 0;
/// Tab number of the first tab of every renderer process.
pub const FIRST_TAB: u32 = 1;

/// One message from the browser: the tab it is for, and the request.
pub type RequestEnvelope = (u32, RendererRequest);
/// One message from a renderer: the tab it is about, and the event.
pub type EventEnvelope = (u32, RendererEvent);

impl Wire for RendererEvent {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Ready => {
                out.u8(0);
            }
            Self::State(state) => {
                out.u8(1);
                state.encode(out);
            }
            Self::FrameBuffer { set, width, height, slot_bytes, slots } => {
                out.u8(2).u32(*set).u32(*width).u32(*height).u64(*slot_bytes).u32(*slots);
            }
            Self::Frame { set, slot, sequence, viewport_revision, document, scroll_offset, scroll_range, band_versions } => {
                out.u8(3).u32(*set).u32(*slot).u64(*sequence).u64(*viewport_revision).u64(*document);
                scroll_offset.encode(out);
                scroll_range.encode(out);
                band_versions.encode(out);
            }
            Self::EvalResult { id, ok, text } => {
                out.u8(4).u64(*id).bool(*ok).str(text);
            }
            Self::Popup { url, background } => {
                out.u8(5).str(url).bool(*background);
            }
            Self::Download { id, name, source, path } => {
                out.u8(6).u64(*id).str(name).str(source).str(path);
            }
            Self::Favicon { icon } => {
                out.u8(7);
                icon.encode(out);
            }
            Self::TickRequest { request } => {
                out.u8(8);
                request.encode(out);
            }
            Self::Cursor { kind, document, viewport_revision } => {
                out.u8(9);
                kind.encode(out);
                out.u64(*document).u64(*viewport_revision);
            }
            Self::PopupOpened { tab, background, link, name } => {
                out.u8(10).u32(*tab).bool(*background).str(link).str(name);
            }
            Self::Closed => {
                out.u8(11);
            }
            Self::Activate => {
                out.u8(12);
            }
            Self::RemoteWindow { json } => {
                out.u8(13).str(json);
            }
            Self::PermissionAsk { id, origin, kinds } => {
                out.u8(14).u64(*id).str(origin);
                kinds.encode(out);
            }
            Self::CookieChange { bytes } => {
                out.u8(15);
                bytes.encode(out);
            }
            Self::Captured { id, png } => {
                out.u8(16).u64(*id);
                png.encode(out);
            }
            Self::Pong { id } => {
                out.u8(17).u64(*id);
            }
            Self::DownloadProgress { id, name, source, received, total, paused, insecure } => {
                out.u8(18).u64(*id).str(name).str(source).u64(*received).u64(*total).bool(*paused).bool(*insecure);
            }
            Self::DownloadEnded { id, canceled, message } => {
                out.u8(19).u64(*id).bool(*canceled).str(message);
            }
            Self::Compositor { bytes } => {
                out.u8(20);
                bytes.encode(out);
            }
            Self::SiteStorage { id, origins } => {
                out.u8(21).u64(*id);
                origins.encode(out);
            }
            Self::DeviceChoose { id, origin, kind, candidates } => {
                out.u8(22).u64(*id).str(origin).str(kind);
                candidates.encode(out);
            }
            Self::Inspector { session, text } => {
                out.u8(23).str(session).str(text);
            }
            Self::Printed { id, message, pdf, pages, thumbs } => {
                out.u8(24).u64(*id).str(message);
                pdf.encode(out);
                out.u32(*pages);
                thumbs.encode(out);
            }
            Self::PrintRequested => {
                out.u8(25);
            }
            Self::Fullscreen { request, enter } => {
                out.u8(26).u64(*request).bool(*enter);
            }
            Self::Exited => {
                out.u8(255);
            }
        }
    }

    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Ready,
            1 => Self::State(input.get()?),
            2 => Self::FrameBuffer {
                set: input.u32()?,
                width: input.u32()?,
                height: input.u32()?,
                slot_bytes: input.u64()?,
                slots: input.u32()?,
            },
            3 => Self::Frame {
                set: input.u32()?,
                slot: input.u32()?,
                sequence: input.u64()?,
                viewport_revision: input.u64()?,
                document: input.u64()?,
                scroll_offset: input.get()?,
                scroll_range: input.get()?,
                band_versions: input.get()?,
            },
            4 => Self::EvalResult { id: input.u64()?, ok: input.bool()?, text: input.string()? },
            5 => Self::Popup { url: input.string()?, background: input.bool()? },
            6 => Self::Download {
                id: input.u64()?,
                name: input.string()?,
                source: input.string()?,
                path: input.string()?,
            },
            7 => Self::Favicon { icon: input.get()? },
            8 => Self::TickRequest { request: input.get()? },
            9 => Self::Cursor { kind: input.get()?, document: input.u64()?, viewport_revision: input.u64()? },
            10 => Self::PopupOpened {
                tab: input.u32()?,
                background: input.bool()?,
                link: input.string()?,
                name: input.string()?,
            },
            11 => Self::Closed,
            12 => Self::Activate,
            13 => Self::RemoteWindow { json: input.string()? },
            14 => Self::PermissionAsk { id: input.u64()?, origin: input.string()?, kinds: input.get()? },
            15 => Self::CookieChange { bytes: input.get()? },
            16 => Self::Captured { id: input.u64()?, png: input.get()? },
            17 => Self::Pong { id: input.u64()? },
            18 => Self::DownloadProgress {
                id: input.u64()?,
                name: input.string()?,
                source: input.string()?,
                received: input.u64()?,
                total: input.u64()?,
                paused: input.bool()?,
                insecure: input.bool()?,
            },
            19 => Self::DownloadEnded { id: input.u64()?, canceled: input.bool()?, message: input.string()? },
            20 => Self::Compositor { bytes: input.get()? },
            21 => Self::SiteStorage { id: input.u64()?, origins: input.get()? },
            22 => Self::DeviceChoose {
                id: input.u64()?,
                origin: input.string()?,
                kind: input.string()?,
                candidates: input.get()?,
            },
            23 => Self::Inspector { session: input.string()?, text: input.string()? },
            24 => Self::Printed {
                id: input.u64()?,
                message: input.string()?,
                pdf: input.get()?,
                pages: input.u32()?,
                thumbs: input.get()?,
            },
            25 => Self::PrintRequested,
            26 => Self::Fullscreen { request: input.u64()?, enter: input.bool()? },
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

/// Storage id of slot `slot` in set `set`, as the engine sees it.
pub fn slot_id(set: u32, slot: u32) -> u64 {
    u64::from(set) << 32 | u64::from(slot)
}

/// Splits a storage id back into set and slot.
pub fn split_slot_id(id: u64) -> (u32, u32) {
    ((id >> 32) as u32, id as u32)
}

// ---- Renderer side: frame slots in shared memory ---------------------------------------

/// A new set of frame slots for one viewport size, made in the renderer.
pub struct FrameSet {
    pub set: u32,
    pub slots: Vec<SharedBuffer>,
}

impl FrameSet {
    /// Creates `FRAME_SLOTS` memfds of `byte_len` bytes and announces them to the
    /// browser (the descriptors go with the message).
    pub fn create(channel: &mut Channel, set: u32, width: u32, height: u32, byte_len: usize) -> Result<Self, IpcError> {
        if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION || byte_len > MAX_SLOT_BYTES {
            return Err(IpcError::Io(io::Error::new(io::ErrorKind::InvalidInput, "bad frame size")));
        }
        let mut slots = Vec::with_capacity(FRAME_SLOTS as usize);
        for _ in 0..FRAME_SLOTS {
            slots.push(SharedBuffer::create("aries-frame", byte_len.max(1)).map_err(IpcError::Io)?);
        }
        let fds: Vec<_> = slots.iter().map(SharedBuffer::fd).collect();
        let event: EventEnvelope = (
            PROCESS_TAB,
            RendererEvent::FrameBuffer { set, width, height, slot_bytes: byte_len as u64, slots: FRAME_SLOTS },
        );
        channel.send_with_fds(&event, &fds)?;
        Ok(Self { set, slots })
    }
}

// ---- Browser side: the renderer process handle -----------------------------------------

/// A frame lent by the renderer. The pixels live in `buffer` (read-only shared
/// memory); the renderer does not paint that slot until it is released.
pub struct LentFrame {
    pub set: u32,
    pub slot: u32,
    pub buffer: Arc<SharedBuffer>,
    pub width: u32,
    pub height: u32,
    pub sequence: u64,
    pub viewport_revision: u64,
    pub document: u64,
    pub band_versions: Vec<u64>,
    pub scroll_offset: (f64, f64),
    pub scroll_range: Option<(f64, f64)>,
}

struct SlotSet {
    width: u32,
    height: u32,
    slots: Vec<Arc<SharedBuffer>>,
}

#[derive(Default)]
struct View {
    state: Option<StateWire>,
    /// The newest two sets; older ones are only kept alive by lent frames.
    sets: HashMap<u32, SlotSet>,
    newest_set: u32,
}

struct Shared {
    view: Mutex<View>,
    dead: AtomicBool,
    routes: Mutex<Routes>,
}

/// Receives the events of one tab after they were checked. `Frame` events come
/// with the lent frame; the listener must keep or drop (release) it.
pub type EventListener = Box<dyn Fn(&RendererEvent, Option<LentFrame>) + Send + Sync>;

/// Where each tab's events go. Events for a tab that has no listener yet (a
/// popup the window has not attached) wait in `queued`.
#[derive(Default)]
struct Routes {
    listeners: HashMap<u32, Arc<EventListener>>,
    queued: HashMap<u32, Vec<(RendererEvent, Option<LentFrame>)>>,
}

/// Events kept for a tab that is not attached yet, at most.
const MAX_QUEUED: usize = 256;

impl Shared {
    fn deliver(&self, tab: u32, event: RendererEvent, lent: Option<LentFrame>) {
        let listener = {
            let Ok(mut routes) = self.routes.lock() else { return };
            // Process-wide events and popup announcements go to any attached tab.
            let target = if tab == PROCESS_TAB || matches!(event, RendererEvent::PopupOpened { .. }) {
                routes.listeners.keys().min().copied()
            } else {
                Some(tab)
            };
            match target.and_then(|target| routes.listeners.get(&target).cloned()) {
                Some(listener) => listener,
                None => {
                    let queue = routes.queued.entry(tab).or_default();
                    if queue.len() < MAX_QUEUED {
                        queue.push((event, lent));
                    }
                    return;
                }
            }
        };
        listener(&event, lent);
    }
}

/// The browser's handle to one renderer process. Several tabs may share it
/// (popups that keep `window.opener`). Dropping the last handle kills the child.
pub struct RendererProcess {
    site: String,
    helper: Mutex<HelperProcess>,
    shared: Arc<Shared>,
}

impl RendererProcess {
    /// Starts a renderer for `site` (a key from `site_key`) with one tab,
    /// `FIRST_TAB`, whose events go to `listener`.
    pub fn spawn(site: &str, profile: Option<&Path>, listener: EventListener) -> io::Result<Arc<Self>> {
        Self::spawn_with_args(site, profile, &[], listener)
    }

    /// Like `spawn`, with extra `--name=value` arguments for the child (for
    /// example `--opener-link=<id>` for a popup whose opener is in another process).
    pub fn spawn_with_args(
        site: &str,
        profile: Option<&Path>,
        extra: &[String],
        listener: EventListener,
    ) -> io::Result<Arc<Self>> {
        let mut arguments = vec![format!("--site={site}")];
        if let Some(profile) = profile {
            arguments.push(format!("--profile-dir={}", profile.display()));
        }
        arguments.extend(extra.iter().cloned());
        let helper = spawn_helper("renderer", &arguments, None)?;
        let _ = helper.channel.stream().set_write_timeout(Some(std::time::Duration::from_secs(10)));
        let mut reader = helper.channel.try_clone()?;
        // Events are small; the pixels travel in shared memory. Window
        // messages between processes (postMessage data) are the largest.
        reader.set_max_frame(64 * 1024 * 1024);
        let mut routes = Routes::default();
        routes.listeners.insert(FIRST_TAB, Arc::new(listener));
        let shared = Arc::new(Shared {
            view: Mutex::default(),
            dead: AtomicBool::new(false),
            routes: Mutex::new(routes),
        });
        let process = Arc::new(Self {
            site: site.to_owned(),
            helper: Mutex::new(helper),
            shared: shared.clone(),
        });
        let weak_process = Arc::downgrade(&process);
        std::thread::Builder::new().name("aries-renderer-reader".into()).spawn(move || {
            loop {
                match reader.recv_with_fds::<EventEnvelope>() {
                    Ok(((tab, event), fds)) => {
                        // A popup must name the tab it announces, and never tab 0 or 1.
                        if let RendererEvent::PopupOpened { tab: popup, .. } = event
                            && (popup != tab || popup <= FIRST_TAB)
                        {
                            break;
                        }
                        match apply_event(&shared, &event, fds) {
                            Ok(lent) => shared.deliver(tab, event, lent),
                            Err(()) => break,
                        }
                    }
                    Err(IpcError::Closed) => break,
                    Err(error) => {
                        eprintln!("aries: renderer connection failed: {error}");
                        break;
                    }
                }
            }
            shared.dead.store(true, Ordering::SeqCst);
            // A connection that ended on a protocol violation may still have a
            // live child: make sure it does not linger (a crashed child is already gone).
            if let Some(process) = weak_process.upgrade()
                && let Ok(mut helper) = process.helper.try_lock()
            {
                let _ = helper.child.kill();
            }
            let listeners: Vec<_> = shared
                .routes
                .lock()
                .map(|routes| routes.listeners.values().cloned().collect())
                .unwrap_or_default();
            for listener in listeners {
                listener(&RendererEvent::Exited, None);
            }
        })?;
        Ok(process)
    }

    pub fn site(&self) -> &str {
        &self.site
    }

    pub fn is_alive(&self) -> bool {
        !self.shared.dead.load(Ordering::SeqCst)
    }

    /// Sends a request for tab `tab`.
    pub fn send(&self, tab: u32, request: &RendererRequest) -> Result<(), IpcError> {
        let mut helper = self.helper.lock().map_err(|_| IpcError::Closed)?;
        let envelope: RequestEnvelope = (tab, request.clone());
        let sent = helper.channel.send(&envelope);
        if let Err(error) = &sent
            && !matches!(error, IpcError::Closed)
        {
            // A renderer that stopped reading (hung or stuck) must not stall the
            // browser's host thread on every later message: end it. The reader
            // thread then reports `Exited` and the tab shows its crashed page.
            let _ = helper.child.kill();
        }
        sent
    }

    /// Attaches a listener to tab `tab` and hands it the events that waited.
    pub fn attach(&self, tab: u32, listener: EventListener) {
        let (listener, queued) = {
            let Ok(mut routes) = self.shared.routes.lock() else { return };
            let listener = Arc::new(listener);
            routes.listeners.insert(tab, listener.clone());
            (listener, routes.queued.remove(&tab).unwrap_or_default())
        };
        for (event, lent) in queued {
            listener(&event, lent);
        }
    }

    /// Detaches tab `tab` and tells the renderer to close it. Returns how many
    /// tabs are still attached.
    pub fn detach(&self, tab: u32) -> usize {
        let _ = self.send(tab, &RendererRequest::CloseTab);
        match self.shared.routes.lock() {
            Ok(mut routes) => {
                routes.listeners.remove(&tab);
                routes.queued.remove(&tab);
                routes.listeners.len()
            }
            Err(_) => 0,
        }
    }

    /// Latest state the renderer reported for any tab.
    pub fn state(&self) -> Option<StateWire> {
        self.shared.view.lock().ok()?.state.clone()
    }
}

impl Drop for RendererProcess {
    fn drop(&mut self) {
        if let Ok(mut helper) = self.helper.lock() {
            // A polite goodbye first; HelperProcess::drop kills the process regardless.
            let envelope: RequestEnvelope = (PROCESS_TAB, RendererRequest::Shutdown);
            let _ = helper.channel.send(&envelope);
        }
    }
}

/// Checks one event against what the browser expects and stores it. `Err`
/// is a protocol violation, which ends the connection.
fn apply_event(
    shared: &Shared,
    event: &RendererEvent,
    fds: Vec<std::os::unix::io::OwnedFd>,
) -> Result<Option<LentFrame>, ()> {
    let mut view = shared.view.lock().map_err(|_| ())?;
    let ok = |valid: bool| if valid { Ok(None) } else { Err(()) };
    match event {
        RendererEvent::Ready => Ok(None),
        RendererEvent::State(state) => {
            if state.editor.as_ref().is_some_and(|editor| !editor.is_valid()) {
                return Err(());
            }
            view.state = Some(state.clone());
            Ok(None)
        }
        RendererEvent::FrameBuffer { set, width, height, slot_bytes, slots } => {
            let (width, height) = (*width, *height);
            if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
                return Err(());
            }
            let needed = u64::from(width) * u64::from(height) * 4;
            if *slots != FRAME_SLOTS || *slot_bytes < needed || *slot_bytes > MAX_SLOT_BYTES as u64 {
                return Err(());
            }
            if fds.len() != *slots as usize || (*set <= view.newest_set && !view.sets.is_empty()) {
                return Err(());
            }
            let mut buffers = Vec::with_capacity(fds.len());
            for fd in fds {
                // The size is read from the file itself, not trusted from the message.
                let buffer = SharedBuffer::open_readonly(fd, needed as usize, MAX_SLOT_BYTES).map_err(|_| ())?;
                buffers.push(Arc::new(buffer));
            }
            let newest = *set;
            view.sets.retain(|known, _| *known + 1 >= newest);
            view.sets.insert(newest, SlotSet { width, height, slots: buffers });
            view.newest_set = newest;
            Ok(None)
        }
        RendererEvent::Frame { set, slot, sequence, viewport_revision, document, scroll_offset, scroll_range, band_versions } => {
            let Some(known) = view.sets.get(set) else {
                // A set already dropped here: the frame is stale. Not an error.
                return Ok(None);
            };
            if *slot >= FRAME_SLOTS || band_versions.len() > MAX_BANDS {
                return Err(());
            }
            if !scroll_offset.0.is_finite() || !scroll_offset.1.is_finite() {
                return Err(());
            }
            if scroll_range.is_some_and(|range| !range.0.is_finite() || !range.1.is_finite()) {
                return Err(());
            }
            Ok(Some(LentFrame {
                set: *set,
                slot: *slot,
                buffer: known.slots[*slot as usize].clone(),
                width: known.width,
                height: known.height,
                sequence: *sequence,
                viewport_revision: *viewport_revision,
                document: *document,
                band_versions: band_versions.clone(),
                scroll_offset: *scroll_offset,
                scroll_range: *scroll_range,
            }))
        }
        RendererEvent::EvalResult { .. }
        | RendererEvent::Popup { .. }
        | RendererEvent::TickRequest { .. }
        | RendererEvent::Closed
        | RendererEvent::Activate => Ok(None),
        // The link is a short alphanumeric id, the name a bounded string.
        RendererEvent::PopupOpened { link, name, .. } => ok(link.len() <= 32
            && link.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && name.len() <= 256),
        // Parsed and checked by the browser's window-message router.
        RendererEvent::RemoteWindow { .. } => Ok(None),
        // One cookie change; the hub parses it (and refuses what is not one).
        RendererEvent::CookieChange { bytes } => ok(bytes.0.len() <= MAX_COOKIE_CHANGE),
        RendererEvent::Captured { png, .. } => ok(png.as_ref().is_none_or(|png| png.0.len() <= MAX_CAPTURE_BYTES)),
        RendererEvent::Pong { .. } => Ok(None),
        RendererEvent::DownloadProgress { name, source, .. } => ok(name.len() <= 512 && source.len() <= 2048),
        RendererEvent::DownloadEnded { message, .. } => ok(message.len() <= 512),
        // Decoded and validated by the compositor (`aries-compositor`); only the size is bounded here.
        // A `TileReadyShm` reply may carry one `memfd` descriptor with tile BGRA pixels.
        RendererEvent::Compositor { bytes } => {
            if bytes.0.len() > MAX_COMPOSITOR_MESSAGE || fds.len() > 1 {
                return Err(());
            }
            if let Some(fd) = fds.into_iter().next() {
                let buffer = SharedBuffer::open_readonly(fd, 4, 1024 * 1024 * 4).map_err(|_| ())?;
                return Ok(Some(LentFrame {
                    set: 0,
                    slot: 0,
                    buffer: Arc::new(buffer),
                    width: 0,
                    height: 0,
                    sequence: 0,
                    viewport_revision: 0,
                    document: 0,
                    band_versions: Vec::new(),
                    scroll_offset: (0.0, 0.0),
                    scroll_range: None,
                }));
            }
            Ok(None)
        }
        // At most 4096 origins, each a short serialized origin.
        RendererEvent::SiteStorage { origins, .. } => ok(origins.len() <= MAX_SITE_STORAGE_ORIGINS
            && origins.iter().all(|origin| origin.len() <= MAX_PERMISSION_ORIGIN)),
        RendererEvent::DeviceChoose { origin, kind, candidates, .. } => ok(origin.len() <= MAX_PERMISSION_ORIGIN
            && kind.len() <= 32
            && !candidates.is_empty()
            && candidates.len() <= 256
            && candidates
                .iter()
                .all(|(key, (name, detail))| key.len() <= 256 && name.len() <= 256 && detail.len() <= 256)),
        // The origin is checked against the process's site by the browser.
        RendererEvent::PermissionAsk { origin, kinds, .. } => ok(origin.len() <= MAX_PERMISSION_ORIGIN
            && !kinds.is_empty()
            && kinds.len() <= MAX_PERMISSION_KINDS
            && kinds.iter().all(|kind| *kind <= PERMISSION_DEVICES)),
        RendererEvent::Cursor { kind, .. } => ok(kind.is_none_or(|kind| kind < 64)),
        RendererEvent::Download { name, source, path, .. } => {
            // Sizes only; the browser validates the path before using it.
            ok(name.len() <= 512 && source.len() <= 2048 && path.len() <= 4096)
        }
        RendererEvent::Favicon { icon } => ok(icon.as_ref().is_none_or(|icon| {
            icon.width > 0
                && icon.height > 0
                && icon.width <= MAX_FAVICON_SIDE
                && icon.height <= MAX_FAVICON_SIDE
                && icon.bgra.0.len() == icon.width as usize * icon.height as usize * 4
        })),
        // The browser's DevTools bridge parses the text; only sizes are bounded here.
        RendererEvent::Inspector { session, text } => {
            ok(session.len() <= MAX_INSPECTOR_SESSION && text.len() <= MAX_INSPECTOR_MESSAGE)
        }
        RendererEvent::Printed { message, pdf, pages, thumbs, .. } => ok(message.len() <= 512
            && pdf.as_ref().is_none_or(|pdf| pdf.0.len() <= MAX_CAPTURE_BYTES)
            && *pages <= 100_000
            && thumbs.len() <= 64
            && thumbs.iter().map(|thumb| thumb.0.len()).sum::<usize>() <= 16 * 1024 * 1024)
        ,
        RendererEvent::PrintRequested => Ok(None),
        RendererEvent::Fullscreen { .. } => Ok(None),
        // Only this process makes `Exited`; a peer sending it is wrong.
        RendererEvent::Exited => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_events_round_trip() {
        let request = RendererRequest::Key {
            event: "keydown".into(),
            key: "a".into(),
            code: "KeyA".into(),
            text: Some("a".into()),
            modifiers: 2,
            repeat: false,
        };
        assert_eq!(RendererRequest::from_bytes(&request.to_bytes()).unwrap(), request);
        let event = RendererEvent::Frame {
            set: 2,
            slot: 1,
            sequence: 5,
            viewport_revision: 2,
            document: 3,
            scroll_offset: (0.0, 12.5),
            scroll_range: Some((0.0, 900.0)),
            band_versions: vec![1, 2, 3],
        };
        assert_eq!(RendererEvent::from_bytes(&event.to_bytes()).unwrap(), event);
        for request in [
            RendererRequest::CookieSnapshot { bytes: Bytes(vec![0, 0, 0, 0]) },
            RendererRequest::CookieChange { bytes: Bytes(vec![2]) },
            RendererRequest::ColorScheme { scheme: 2 },
            RendererRequest::PermissionOverrides { entries: vec![("https://a.test".into(), ("camera".into(), "granted".into()))] },
            RendererRequest::Capture { id: 1, full_page: true },
            RendererRequest::SiteStorageList { id: 2 },
            RendererRequest::SiteStorageClear { id: 3, origins: vec!["https://a.test".to_owned()] },
            RendererRequest::DeviceChosen { id: 4, key: Some("usb:1".to_owned()) },
            RendererRequest::DownloadControl { id: 2, action: 1 },
            RendererRequest::Inspector {
                session: "dt-1".to_owned(),
                action: INSPECTOR_DISPATCH,
                text: "{\"id\":1,\"method\":\"Debugger.enable\"}".to_owned(),
            },
            RendererRequest::Emulation { json: "{\"metrics\":{\"width\":390}}".to_owned() },
            RendererRequest::DomDebugger { id: 8, json: "{\"op\":\"xhr\"}".to_owned() },
        ] {
            assert_eq!(RendererRequest::from_bytes(&request.to_bytes()).unwrap(), request);
        }
        let answer = RendererRequest::PermissionAnswer { id: 9, allow: true };
        assert_eq!(RendererRequest::from_bytes(&answer.to_bytes()).unwrap(), answer);
        let drop = RendererRequest::DropFiles {
            position: (1.0, 2.0),
            modifiers: 0,
            files: vec![DropFileWire {
                name: "a.txt".into(),
                mime_type: "text/plain".into(),
                last_modified: 5.0,
                bytes: Bytes(vec![1, 2]),
            }],
        };
        assert_eq!(RendererRequest::from_bytes(&drop.to_bytes()).unwrap(), drop);
        let edit = RendererRequest::Edit {
            target: 1,
            revision: 2,
            sequence: 3,
            previous: Some(2),
            action: EditActionWire::Compose { range: Some((0, 1)), text: "é".into(), selection: None },
        };
        assert_eq!(RendererRequest::from_bytes(&edit.to_bytes()).unwrap(), edit);
        let editor = EditorWire {
            target: 1,
            revision: 4,
            text: "hello".into(),
            password: false,
            text_start: 0,
            selection: (1, 3),
            reversed: false,
            marked: Some((1, 2)),
            caret_rect: Some([1.0, 2.0, 1.0, 16.0]),
            mark_rects: vec![(1, [0.0, 0.0, 4.0, 16.0])],
        };
        assert!(editor.is_valid());
        let state = StateWire { editor: Some(editor), editor_ack: Some(3), ..StateWire::default() };
        assert_eq!(StateWire::from_bytes(&state.to_bytes()).unwrap(), state);
        for event in [
            RendererEvent::Popup { url: "https://a.test/".into(), background: true },
            RendererEvent::Download { id: 7, name: "f".into(), source: "s".into(), path: "/p".into() },
            RendererEvent::Favicon { icon: Some(FaviconWire { width: 1, height: 1, bgra: Bytes(vec![0; 4]) }) },
            RendererEvent::TickRequest { request: Some(3) },
            RendererEvent::Cursor { kind: Some(2), document: 1, viewport_revision: 4 },
            RendererEvent::PopupOpened { tab: 2, background: false, link: "k1".into(), name: "side".into() },
            RendererEvent::Closed,
            RendererEvent::Activate,
            RendererEvent::PermissionAsk { id: 9, origin: "https://a.test".into(), kinds: vec![0, 1] },
            RendererEvent::CookieChange { bytes: Bytes(vec![2]) },
            RendererEvent::Captured { id: 3, png: Some(Bytes(vec![1, 2])) },
            RendererEvent::Pong { id: 4 },
            RendererEvent::Inspector { session: "dt-1".to_owned(), text: "{\"id\":1,\"result\":{}}".to_owned() },
            RendererEvent::SiteStorage { id: 5, origins: vec!["https://a.test".to_owned()] },
            RendererEvent::DeviceChoose {
                id: 6,
                origin: "https://a.test".to_owned(),
                kind: "USB device".to_owned(),
                candidates: vec![("usb:1".to_owned(), ("Key".to_owned(), "USB 1050:0407".to_owned()))],
            },
            RendererEvent::DownloadProgress { id: 1, name: "f".into(), source: "s".into(), received: 5, total: 9, paused: false, insecure: true },
            RendererEvent::DownloadEnded { id: 1, canceled: false, message: "x".into() },
        ] {
            assert_eq!(RendererEvent::from_bytes(&event.to_bytes()).unwrap(), event);
        }
        // `Exited` is local only: it must not decode from the wire.
        assert!(RendererEvent::from_bytes(&[255]).is_err());
    }

    #[test]
    fn events_for_unattached_tabs_wait_and_process_events_reach_a_tab() {
        let shared = Shared { view: Mutex::default(), dead: AtomicBool::new(false), routes: Mutex::default() };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        shared.routes.lock().unwrap().listeners.insert(
            FIRST_TAB,
            Arc::new(Box::new(move |event: &RendererEvent, _lent: Option<LentFrame>| {
                record.lock().unwrap().push(event.clone());
            }) as EventListener),
        );
        shared.deliver(PROCESS_TAB, RendererEvent::Ready, None);
        shared.deliver(5, RendererEvent::Activate, None);
        assert_eq!(seen.lock().unwrap().as_slice(), &[RendererEvent::Ready]);
        assert_eq!(shared.routes.lock().unwrap().queued.get(&5).map(Vec::len), Some(1));
    }

    #[test]
    fn popup_announcements_carry_a_checked_link_and_name() {
        let shared = Shared { view: Mutex::default(), dead: AtomicBool::new(false), routes: Mutex::default() };
        let popup = |link: &str, name: &str| RendererEvent::PopupOpened {
            tab: 2,
            background: false,
            link: link.to_owned(),
            name: name.to_owned(),
        };
        // No link (an anchor popup) and a well-formed one both pass.
        assert!(apply_event(&shared, &popup("", "side"), Vec::new()).is_ok());
        assert!(apply_event(&shared, &popup("k1x9", ""), Vec::new()).is_ok());
        // A link that is not a short alphanumeric id, or a huge name, ends the connection.
        assert!(apply_event(&shared, &popup("not a link", ""), Vec::new()).is_err());
        assert!(apply_event(&shared, &popup(&"a".repeat(33), ""), Vec::new()).is_err());
        assert!(apply_event(&shared, &popup("", &"n".repeat(257)), Vec::new()).is_err());
        // The wire form keeps both strings.
        let event = popup("k1x9", "side");
        assert_eq!(RendererEvent::from_bytes(&event.to_bytes()).unwrap(), event);
    }

    #[test]
    fn editor_offsets_outside_the_text_are_refused() {
        let editor = EditorWire {
            target: 0,
            revision: 0,
            text: "ab".into(),
            password: false,
            text_start: 0,
            selection: (0, 9),
            reversed: false,
            marked: None,
            caret_rect: None,
            mark_rects: Vec::new(),
        };
        assert!(!editor.is_valid());
    }

    #[test]
    fn frame_sets_are_announced_with_one_descriptor_per_slot() {
        let (mut renderer, mut browser) = Channel::pair().unwrap();
        let set = FrameSet::create(&mut renderer, 1, 4, 4, 64).unwrap();
        assert_eq!(set.slots.len(), FRAME_SLOTS as usize);
        let ((tab, event), fds): (EventEnvelope, _) = browser.recv_with_fds().unwrap();
        assert_eq!(tab, PROCESS_TAB);
        assert!(matches!(event, RendererEvent::FrameBuffer { set: 1, slots: FRAME_SLOTS, .. }));
        assert_eq!(fds.len(), FRAME_SLOTS as usize);
        let shared = Shared { view: Mutex::default(), dead: AtomicBool::new(false), routes: Mutex::default() };
        assert!(apply_event(&shared, &event, fds).is_ok());
        let frame = RendererEvent::Frame {
            set: 1,
            slot: 2,
            sequence: 1,
            viewport_revision: 1,
            document: 1,
            scroll_offset: (0.0, 0.0),
            scroll_range: None,
            band_versions: Vec::new(),
        };
        let lent = apply_event(&shared, &frame, Vec::new()).unwrap().unwrap();
        assert_eq!((lent.set, lent.slot, lent.width), (1, 2, 4));
        assert_eq!(split_slot_id(slot_id(lent.set, lent.slot)), (1, 2));
    }
}
