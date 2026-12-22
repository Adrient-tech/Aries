use std::{ops::Range, rc::Rc, sync::Arc};

use gpui::{
    App, BgraImage, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase,
    ElementInputHandler, EntityInputHandler, ExternalPaths, FocusHandle, KeyDownEvent, KeyUpEvent,
    Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad,
    Pixels, Point, ScrollWheelEvent, Subscription, TouchPhase, UTF16Selection, Window, canvas, div,
    point, prelude::*, px, rgb, size,
};
use aries_core::{
    RendererDocumentLifecycleIdentity, RendererViewportCursorKind, RendererViewportEditAction,
    RendererViewportEditor, RendererViewportPointerInput, RendererViewportWheelInput,
    RendererViewportWheelPhase,
    page::{VIEWPORT_BAND_HEIGHT, ViewportFrameRef, ViewportOutput},
    protocol_types::{DocumentActivity, ViewportSurface},
};
use tokio::sync::{mpsc, oneshot, watch};

use crate::gpu_layers::GpuLayerPainter;
use crate::host::{ContextTarget, KeyInput, TabCommand};
use crate::text_input::AriesTextInputBridge;

#[path = "compositor_view.rs"]
mod compositor_view;
#[path = "touch_input.rs"]
mod touch_input;
#[path = "touch_view.rs"]
mod touch_view;

#[derive(Clone, Copy)]
struct WheelRoute {
    document: RendererDocumentLifecycleIdentity,
    viewport_revision: u64,
    phased: bool,
}

/// Time without input before animations drop to the idle frame rate.
const IDLE_AFTER: std::time::Duration = std::time::Duration::from_millis(1500);
/// Idle frame interval: 30 frames per second.
const IDLE_FRAME_INTERVAL: std::time::Duration = std::time::Duration::from_micros(33_000);

/// Duration of the predicted wheel-scroll ease-out on the window side.
const ASYNC_SCROLL_DURATION: std::time::Duration = std::time::Duration::from_millis(120);
/// A prediction is dropped when the page has not caught up this long after the
/// last wheel event (for example when the page cannot scroll that far).
const ASYNC_SCROLL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1000);

/// Root scroll state reported with the frame currently on screen.
#[derive(Clone, Copy)]
struct FrameScroll {
    document: RendererDocumentLifecycleIdentity,
    viewport_revision: u64,
    /// Root scroll offset the frame pixels were painted at, in CSS px.
    offset: (f64, f64),
    /// Largest root scroll offset in CSS px, if known.
    range: Option<(f64, f64)>,
}

/// Predicted root scroll offset, shown before the page has painted it. The
/// last frame image is shifted by `predicted - frame offset` until a frame
/// arrives that has caught up. Async scrolling keeps the wheel responsive
/// while the page thread is busy.
#[derive(Clone, Copy)]
struct AsyncScroll {
    document: RendererDocumentLifecycleIdentity,
    viewport_revision: u64,
    from: (f64, f64),
    target: (f64, f64),
    started: std::time::Instant,
    last_wheel: std::time::Instant,
}

impl AsyncScroll {
    /// Eased position at `now`: cubic ease-out from `from` to `target`.
    fn current(&self, now: std::time::Instant) -> (f64, f64) {
        let t = (now.duration_since(self.started).as_secs_f64()
            / ASYNC_SCROLL_DURATION.as_secs_f64())
        .clamp(0., 1.);
        let eased = 1. - (1. - t).powi(3);
        (
            self.from.0 + (self.target.0 - self.from.0) * eased,
            self.from.1 + (self.target.1 - self.from.1) * eased,
        )
    }
}

/// Page animations drop to `IDLE_FRAME_INTERVAL` after `IDLE_AFTER` without
/// input only with `ARIES_IDLE_30FPS=1`. By default a page that asks for
/// display ticks (running requestAnimationFrame, CSS or scroll-driven
/// animation) gets every vsync: halving its rate made intro animations and
/// timeline libraries step visibly. Pages with nothing animating request no
/// ticks, so they cost nothing either way.
fn idle_throttle_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARIES_IDLE_30FPS").is_ok_and(|value| value == "1"))
}

/// Async scrolling is on unless `ARIES_ASYNC_SCROLL=0`.
fn async_scroll_enabled() -> bool {
    std::env::var("ARIES_ASYNC_SCROLL").map_or(true, |value| value != "0")
}

/// Events the surface reports to the browser window.
pub enum SurfaceEvent {
    /// Right click at a window position; the page facts arrive on `target`.
    ContextMenu {
        position: Point<Pixels>,
        target: Rc<std::cell::RefCell<Option<oneshot::Receiver<ContextTarget>>>>,
    },
    /// A mouse button went down on the page. In a split view the window makes
    /// the tab of this surface the active one.
    Pressed,
}

impl gpui::EventEmitter<SurfaceEvent> for AriesSurface {}

pub struct AriesSurface {
    pub focus: FocusHandle,
    commands: Option<mpsc::UnboundedSender<TabCommand>>,
    output: Option<Arc<ViewportOutput>>,
    display_ticks: Option<watch::Sender<(u64, std::time::Instant)>>,
    display_tick_pending: bool,
    /// Last keyboard, pointer or wheel input sent to the page.
    last_input: std::cell::Cell<std::time::Instant>,
    /// Last display tick handed to the page.
    last_tick: std::time::Instant,
    activity: Option<DocumentActivity>,
    bounds: Option<Bounds<Pixels>>,
    viewport: Option<ViewportSurface>,
    revision: u64,
    zoom: f64,
    buttons: i32,
    pointer_over: bool,
    image: Option<ViewportImage>,
    document: Option<RendererDocumentLifecycleIdentity>,
    presented: Option<(RendererDocumentLifecycleIdentity, u64)>,
    wheel_route: Option<WheelRoute>,
    async_scroll_enabled: bool,
    frame_scroll: Option<FrameScroll>,
    async_scroll: Option<AsyncScroll>,
    text_input: AriesTextInputBridge,
    /// GPU canvases drawn over the page image (see `gpu_layers.rs`).
    layers: GpuLayerPainter,
    /// Where the page image of this paint went (scroll prediction included);
    /// the layers are drawn relative to it.
    layer_bounds: Option<Bounds<Pixels>>,
    /// The compositor thread of this surface (`ARIES_COMPOSITOR` not `0`).
    compositor: Option<compositor_view::SurfaceCompositor>,
    /// Where this viewport sits, for the platform thread that offers raw touches.
    touch_region: Arc<touch_view::TouchRegion>,
    /// The touch contacts on this viewport.
    touches: touch_view::Touches,
    _subscriptions: Vec<Subscription>,
}

struct ViewportBandImage {
    start: u32,
    end: u32,
    version: u64,
    texture: Rc<BgraImage>,
}

struct ViewportImage {
    width: u32,
    height: u32,
    banded: bool,
    bands: Vec<ViewportBandImage>,
    /// Page background (0xRRGGBB) sampled from the frame. Fills the part of a
    /// resized view that the old, native-size image does not cover.
    background: u32,
}

/// Most common colour along the right edge of a BGRA frame.
fn sample_background(pixels: &[u8], width: u32, height: u32) -> Option<u32> {
    if width == 0 || height == 0 {
        return None;
    }
    let mut samples = [0u32; 5];
    for (slot, step) in samples.iter_mut().zip(1..=5u64) {
        let y = (u64::from(height - 1) * step / 6) as usize;
        let x = width as usize - 1;
        let at = (y * width as usize + x) * 4;
        let bgr = pixels.get(at..at + 3)?;
        *slot = (u32::from(bgr[2]) << 16) | (u32::from(bgr[1]) << 8) | u32::from(bgr[0]);
    }
    samples
        .iter()
        .copied()
        .max_by_key(|candidate| samples.iter().filter(|other| *other == candidate).count())
}

impl ViewportImage {
    fn new(
        frame: &ViewportFrameRef<'_>,
        bounds: Bounds<Pixels>,
        window: &Window,
        previous: Option<&Self>,
    ) -> anyhow::Result<Self> {
        let scale = window.scale_factor();
        let width = frame.layout.width;
        let height = frame.layout.height;
        // Sample each atlas tile at device-pixel centers. Fractional resampling
        // at a band boundary requires the whole-frame image to avoid seams.
        let banded = frame.band_versions.len() == height.div_ceil(VIEWPORT_BAND_HEIGHT) as usize
            && frame.band_versions.len() > 1
            && Self::bands_fit(bounds, scale, width, height);
        let previous = previous.filter(|image| {
            image.width == width && image.height == height && image.banded == banded
        });
        let band_height = if banded { VIEWPORT_BAND_HEIGHT } else { height };
        let mut bands = Vec::new();
        for index in 0..height.div_ceil(band_height) {
            let start = index * band_height;
            let end = (start + band_height).min(height);
            let version = if banded {
                frame.band_versions[index as usize]
            } else {
                frame.sequence
            };
            let cached = previous
                .and_then(|image| image.bands.get(index as usize))
                .filter(|band| band.version == version);
            let texture = if let Some(cached) = cached {
                cached.texture.clone()
            } else {
                Rc::new(BgraImage::new(size(width.into(), (end - start).into()))?)
            };
            bands.push(ViewportBandImage {
                start,
                end,
                version,
                texture,
            });
        }
        let background = frame
            .pixels
            .and_then(|pixels| sample_background(pixels, width, height))
            .or_else(|| previous.map(|image| image.background))
            .unwrap_or(0xffffff);
        Ok(Self {
            width,
            height,
            banded,
            bands,
            background,
        })
    }

    fn bands_fit(bounds: Bounds<Pixels>, scale: f32, width: u32, height: u32) -> bool {
        f32::from(bounds.size.width) * scale == width as f32
            && f32::from(bounds.size.height) * scale == height as f32
            && (f32::from(bounds.origin.x) * scale).fract() == 0.0
            && (f32::from(bounds.origin.y) * scale).fract() == 0.0
    }

    /// The image is always drawn at its native size, anchored top-left. While
    /// a new frame for a resized view is pending the old image is clipped or
    /// leaves the background visible, never stretched.
    fn paint_bounds(&self, bounds: Bounds<Pixels>, window: &Window) -> Bounds<Pixels> {
        let scale = window.scale_factor().max(f32::EPSILON);
        let native = size(
            px(self.width as f32 / scale),
            px(self.height as f32 / scale),
        );
        // A frame that already fits the view keeps the exact view bounds so
        // fractional layout never leaves a seam.
        if (f32::from(native.width) - f32::from(bounds.size.width)).abs() < 1.0
            && (f32::from(native.height) - f32::from(bounds.size.height)).abs() < 1.0
        {
            return bounds;
        }
        Bounds::new(window.pixel_snap_point(bounds.origin), native)
    }

    fn paint(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        pixels: Option<&[u8]>,
    ) -> anyhow::Result<bool> {
        let full = bounds;
        let bounds = self.paint_bounds(bounds, window);
        if bounds.size.width < full.size.width || bounds.size.height < full.size.height {
            window.paint_quad(PaintQuad::new(full).background(rgb(self.background)));
        }
        window.with_content_mask(
            Some(ContentMask {
                bounds: full,
                fade_out: Default::default(),
            }),
            |window| self.paint_bands(bounds, window, pixels),
        )
    }

    fn paint_bands(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        pixels: Option<&[u8]>,
    ) -> anyhow::Result<bool> {
        let row_bytes = self.width as usize * 4;
        for band in &self.bands {
            let top = bounds.size.height * (band.start as f32 / self.height as f32);
            let bottom = bounds.size.height * (band.end as f32 / self.height as f32);
            let band_bounds = Bounds {
                origin: point(bounds.origin.x, bounds.origin.y + top),
                size: size(bounds.size.width, bottom - top),
            };
            let bytes = match pixels {
                Some(pixels) => {
                    match pixels.get(band.start as usize * row_bytes..band.end as usize * row_bytes)
                    {
                        Some(bytes) => Some(bytes),
                        None => return Ok(false),
                    }
                }
                None => None,
            };
            if !window.paint_bgra_image(band_bounds, &band.texture, bytes)? {
                return Ok(false);
            }
        }
        Ok(!self.bands.is_empty())
    }

    fn release_replaced(&self, kept: Option<&Self>, window: &mut Window) {
        for (index, band) in self.bands.iter().enumerate() {
            if kept
                .and_then(|image| image.bands.get(index))
                .is_none_or(|next| !Rc::ptr_eq(&band.texture, &next.texture))
            {
                window.drop_bgra_image(&band.texture);
            }
        }
    }
}

impl AriesSurface {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let activation = cx.observe_window_activation(window, |surface, window, _| {
            if !window.is_window_active() {
                surface.finish_composition();
                surface.cancel_wheel();
            }
            surface.sync_activity(window);
        });
        let focus_in = cx.on_focus_in(&focus, window, |surface, window, _| {
            surface.sync_activity(window);
        });
        let focus_out = cx.on_focus_out(&focus, window, |surface, _, window, _| {
            surface.finish_composition();
            surface.sync_activity(window);
        });
        // The compositor wakes the window from its own thread after each
        // frame and each report for the page.
        let (wake_tx, mut wake_rx) = watch::channel(0u64);
        let compositor = compositor_view::SurfaceCompositor::new(Arc::new(move || {
            wake_tx.send_modify(|count| *count = count.wrapping_add(1));
        }));
        if compositor.is_some() {
            cx.spawn_in(window, async move |view, cx| {
                while wake_rx.changed().await.is_ok() {
                    let alive = cx
                        .update(|_, cx| {
                            view.update(cx, |surface, cx| {
                                surface.drain_compositor_events();
                                cx.notify();
                            })
                            .is_ok()
                        })
                        .unwrap_or(false);
                    if !alive {
                        break;
                    }
                }
            })
            .detach();
        }
        // Raw touches (Wayland wl_touch, X11 XInput2) that start on this viewport.
        let (touch_region, mut touch_rx) = touch_view::TouchRegion::new(window.window_handle());
        cx.spawn_in(window, async move |view, cx| {
            while let Some(event) = touch_rx.recv().await {
                let alive = cx
                    .update(|window, cx| view.update(cx, |surface, cx| surface.touch(event, window, cx)).is_ok())
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        // HDR state of the output (Wayland colour management) for the page and the video path.
        cx.spawn_in(window, async move |view, cx| {
            let mut seen = u64::MAX;
            loop {
                let generation = gpui_wgpu::hdr_state::generation();
                if generation != seen {
                    seen = generation;
                    let state = gpui_wgpu::hdr_state::current();
                    aries_gpu_layer::hdr::set_display_hdr(state.display_hdr, state.swapchain_hdr, state.headroom);
                    let alive = cx.update(|_, cx| view.update(cx, |_, cx| cx.notify()).is_ok()).unwrap_or(false);
                    if !alive {
                        break;
                    }
                }
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
            }
        })
        .detach();
        Self {
            focus,
            commands: None,
            output: None,
            display_ticks: None,
            display_tick_pending: false,
            last_input: std::cell::Cell::new(std::time::Instant::now()),
            last_tick: std::time::Instant::now(),
            activity: None,
            bounds: None,
            viewport: None,
            revision: 0,
            zoom: 1.,
            buttons: 0,
            pointer_over: false,
            image: None,
            document: None,
            presented: None,
            wheel_route: None,
            async_scroll_enabled: async_scroll_enabled(),
            frame_scroll: None,
            async_scroll: None,
            text_input: AriesTextInputBridge::default(),
            layers: GpuLayerPainter::new(window, cx),
            layer_bounds: None,
            compositor,
            touch_region,
            touches: touch_view::Touches::default(),
            _subscriptions: vec![activation, focus_in, focus_out],
        }
    }

    pub fn select_tab(
        &mut self,
        connection: Option<&crate::host::TabConnection>,
        zoom: f64,
        document: Option<RendererDocumentLifecycleIdentity>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_composition();
        self.clear_frame(window, cx);
        self.send(TabCommand::Activity(DocumentActivity::new(false, false)));
        self.commands = connection.map(|tab| tab.commands.clone());
        self.output = connection.map(|tab| tab.viewport.clone());
        self.display_ticks = connection.and_then(|tab| tab.display_ticks.clone());
        self.activity = None;
        self.viewport = None;
        self.document = document;
        self.zoom = zoom;
        self.sync_activity(window);
    }

    fn display_tick_sender(&self) -> Option<&watch::Sender<(u64, std::time::Instant)>> {
        self.display_ticks.as_ref().filter(|clock| {
            !clock.is_closed()
                && self.viewport.is_some()
                && self
                    .output
                    .as_ref()
                    .is_some_and(|output| output.display_tick_request() == Some(self.revision))
        })
    }

    pub(crate) fn request_display_tick(&mut self, window: &mut Window, cx: &Context<Self>) {
        if self.display_tick_pending || self.display_tick_sender().is_none() {
            return;
        }
        self.display_tick_pending = true;
        cx.on_next_frame(window, |surface, window, cx| {
            surface.display_tick_pending = false;
            let now = std::time::Instant::now();
            // While nobody is typing, clicking or scrolling, page animations
            // run at a lower frame rate. The first input restores full rate.
            let idle = idle_throttle_enabled()
                && now.duration_since(surface.last_input.get()) > IDLE_AFTER;
            if idle && now.duration_since(surface.last_tick) < IDLE_FRAME_INTERVAL {
                surface.request_display_tick(window, cx);
                return;
            }
            if let Some(clock) = surface.display_tick_sender() {
                clock.send_replace((surface.revision, now));
                surface.last_tick = now;
                surface.request_display_tick(window, cx);
            }
        });
    }

    pub fn set_zoom(&mut self, zoom: f64, cx: &mut Context<Self>) {
        self.zoom = zoom;
        cx.notify();
    }

    pub fn clear_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pointer();
        self.cancel_wheel();
        self.presented = None;
        self.frame_scroll = None;
        self.async_scroll = None;
        self.drop_image(window);
        if let Some(compositor) = self.compositor.as_mut() {
            compositor.reset(window);
        }
        cx.notify();
    }

    fn drop_image(&mut self, window: &mut Window) {
        self.layers.clear(window);
        let Some(image) = self.image.take() else {
            return;
        };
        image.release_replaced(None, window);
    }

    fn is_current_frame(&self, frame: &ViewportFrameRef<'_>) -> bool {
        self.viewport.is_some()
            && self.document == Some(frame.document)
            && self.revision == frame.viewport_revision
    }

    fn is_new_frame(&self, frame: &ViewportFrameRef<'_>) -> bool {
        self.presented.is_none_or(|(document, sequence)| {
            document != frame.document || sequence < frame.sequence
        })
    }

    fn paint_image(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> anyhow::Result<()> {
        self.layer_bounds = None;
        let result = self.paint_page_image(bounds, window);
        // GPU canvases go over the page image, every display frame, from the
        // newest frame their canvas finished.
        if let (Some(shifted), Some(viewport)) = (self.layer_bounds.take(), self.viewport) {
            self.layers.paint(
                shifted,
                (viewport.inner_width as f32, viewport.inner_height as f32),
                window,
            );
        }
        result
    }

    fn paint_page_image(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> anyhow::Result<()> {
        if self
            .output
            .clone()
            .and_then(|output| output.read(|frame| self.paint_ready_image(frame, bounds, window)))
            .transpose()?
            .unwrap_or(false)
        {
            return Ok(());
        }
        if self.layers.has_page_image() {
            let shifted = self.shifted_bounds(bounds, window);
            self.layer_bounds = Some(shifted);
            if let Some(viewport) = self.viewport {
                self.layers.paint_page(
                    shifted,
                    (viewport.inner_width as f32, viewport.inner_height as f32),
                    window,
                );
            }
            return Ok(());
        }
        if self.image.is_some() {
            let shifted = self.shifted_bounds(bounds, window);
            self.layer_bounds = Some(shifted);
            if let Some(image) = self.image.as_ref() {
                image.paint(shifted, window, None)?;
            }
        }
        Ok(())
    }

    /// Bounds moved by the predicted scroll that the last frame lacks. Also
    /// ends the prediction once a frame has caught up, and asks for another
    /// window frame while it is still running.
    fn shifted_bounds(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> Bounds<Pixels> {
        let Some(pending) = self.async_scroll else {
            return bounds;
        };
        let frame = self.frame_scroll.filter(|frame| {
            frame.document == pending.document
                && frame.viewport_revision == pending.viewport_revision
                && self.document == Some(frame.document)
                && self.revision == frame.viewport_revision
        });
        let (Some(frame), Some(surface)) = (frame, self.viewport) else {
            self.async_scroll = None;
            return bounds;
        };
        let now = std::time::Instant::now();
        let caught_up = (pending.target.0 - frame.offset.0).abs() < 0.5
            && (pending.target.1 - frame.offset.1).abs() < 0.5;
        let finished = now.duration_since(pending.started) >= ASYNC_SCROLL_DURATION;
        if caught_up || (finished && now.duration_since(pending.last_wheel) > ASYNC_SCROLL_TIMEOUT)
        {
            self.async_scroll = None;
            return bounds;
        }
        // Keep painting until the page catches up or the prediction times out.
        window.request_animation_frame();
        let predicted = pending.current(now);
        // Shift only toward the target. If the page is already past the
        // predicted position, the frame is ahead and needs no shift.
        let shift = |predicted: f64, frame: f64, target: f64| {
            let shift = predicted - frame;
            if shift * (target - frame) > 0. { shift } else { 0. }
        };
        let dx = shift(predicted.0, frame.offset.0, pending.target.0);
        let dy = shift(predicted.1, frame.offset.1, pending.target.1);
        let scale = window.scale_factor();
        let to_window = |css: f64, bounds_len: Pixels, viewport_len: u32| {
            let pixels = css as f32 * f32::from(bounds_len) / viewport_len.max(1) as f32;
            // Whole device pixels keep the image sampling crisp.
            px(-(pixels * scale).round() / scale)
        };
        let mut shifted = bounds;
        shifted.origin.x += to_window(dx, bounds.size.width, surface.inner_width);
        shifted.origin.y += to_window(dy, bounds.size.height, surface.inner_height);
        shifted
    }

    /// Starts or extends a predicted root scroll for one wheel event. Only
    /// predicts along an axis where the last frame says the root can still
    /// scroll in the wheel direction. Wheel events over an inner scroller
    /// cannot be told apart here; the prediction then ends by timeout.
    fn predict_scroll(
        &mut self,
        document: RendererDocumentLifecycleIdentity,
        event: &ScrollWheelEvent,
    ) {
        // Ctrl+wheel zooms the page instead of scrolling it.
        if !self.async_scroll_enabled || event.modifiers.control || event.modifiers.platform {
            return;
        }
        let Some(frame) = self.frame_scroll.filter(|frame| {
            frame.document == document && frame.viewport_revision == self.revision
        }) else {
            return;
        };
        let Some(range) = frame.range else {
            return;
        };
        let delta = event.delta.pixel_delta(px(40.));
        let delta = (
            -f64::from(f32::from(delta.x)) / self.zoom,
            -f64::from(f32::from(delta.y)) / self.zoom,
        );
        let now = std::time::Instant::now();
        let previous = self.async_scroll.filter(|pending| {
            pending.document == document && pending.viewport_revision == self.revision
        });
        let (shown, target) = previous.map_or((frame.offset, frame.offset), |pending| {
            (pending.current(now), pending.target)
        });
        let step = |target: f64, delta: f64, max: f64| {
            if delta > 0. && target < max || delta < 0. && target > 0. {
                (target + delta).clamp(0., max)
            } else {
                target
            }
        };
        let next = (
            step(target.0, delta.0, range.0),
            step(target.1, delta.1, range.1),
        );
        if next == target {
            return;
        }
        self.async_scroll = Some(AsyncScroll {
            document,
            viewport_revision: self.revision,
            // Precise (touchpad) deltas are already smooth. Move at once.
            from: if event.delta.precise() { next } else { shown },
            target: next,
            started: now,
            last_wheel: now,
        });
    }

    /// After a tab switch the tab's own last frame (older viewport revision)
    /// is shown at native size until the frame for the new size arrives.
    fn paint_placeholder(
        &mut self,
        frame: &ViewportFrameRef<'_>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> anyhow::Result<bool> {
        let Some(pixels) = frame.pixels else {
            return Ok(false);
        };
        if self.viewport.is_none()
            || self.image.is_some()
            || self.document != Some(frame.document)
            || frame.viewport_revision >= self.revision
        {
            return Ok(false);
        }
        let image = ViewportImage::new(frame, bounds, window, None)?;
        let result = image.paint(bounds, window, Some(pixels));
        if !matches!(result, Ok(true)) {
            image.release_replaced(None, window);
            return result;
        }
        self.image = Some(image);
        Ok(true)
    }

    fn paint_ready_image(
        &mut self,
        frame: ViewportFrameRef<'_>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
    ) -> anyhow::Result<bool> {
        if !self.is_current_frame(&frame) {
            // The page has not committed this resized view yet. Keep the
            // compositor's newest frame on screen, scaled into the new bounds,
            // instead of blanking the page until the next commit arrives.
            if self.document == Some(frame.document)
                && let Some(compositor) = self.compositor.as_mut()
                && compositor.paint(bounds, self.zoom as f32, window, &mut self.layers)
            {
                if let Some((canvas, css)) = compositor.canvas_bounds(bounds, self.zoom as f32) {
                    self.layers.paint(canvas, css, window);
                }
                return Ok(true);
            }
            return self.paint_placeholder(&frame, bounds, window);
        }
        self.frame_scroll = Some(FrameScroll {
            document: frame.document,
            viewport_revision: frame.viewport_revision,
            offset: frame.scroll_offset,
            range: frame.scroll_range,
        });
        // The compositor draws this frame: hand the commit over and draw the
        // compositor's newest frame (it may be ahead of the page).
        if let Some(commit) = frame.compositor
            && self.compositor.is_some()
        {
            let new_frame = self.is_new_frame(&frame);
            let viewport = self.viewport.map_or(aries_compositor::Size::default(), |surface| {
                aries_compositor::Size::new(surface.inner_width as f32, surface.inner_height as f32)
            });
            if new_frame {
                self.layers.set(frame.gpu_layers, frame.gpu_overlays, frame.gpu_image);
            }
            self.async_scroll = None;
            self.layer_bounds = None;
            let Some(compositor) = self.compositor.as_mut() else { return Ok(false) };
            compositor.hand_over(commit, viewport);
            if compositor.paint(bounds, self.zoom as f32, window, &mut self.layers) {
                if let Some((canvas, css)) = compositor.canvas_bounds(bounds, self.zoom as f32) {
                    self.layers.paint(canvas, css, window);
                }
            } else {
                // No compositor frame yet (the first commit is on its way).
                window.paint_quad(PaintQuad::new(bounds).background(rgb(0xffffff)));
                window.request_animation_frame();
            }
            if let Some(old) = self.image.take() {
                old.release_replaced(None, window);
            }
            self.presented = Some((frame.document, frame.sequence));
            return Ok(true);
        }
        let bounds = self.shifted_bounds(bounds, window);
        self.layer_bounds = Some(bounds);
        if self.is_new_frame(&frame) {
            self.layers.set(frame.gpu_layers, frame.gpu_overlays, frame.gpu_image);
        }
        if let Some(image) = self.image.as_ref() {
            self.layers.set_background(image.background);
        }
        if self.layers.has_page_image()
            && let Some(viewport) = self.viewport
            && self.layers.paint_page(
                bounds,
                (viewport.inner_width as f32, viewport.inner_height as f32),
                window,
            )
        {
            // The page image stayed on the GPU: no CPU image to keep.
            if let Some(old) = self.image.take() {
                old.release_replaced(None, window);
            }
            self.presented = Some((frame.document, frame.sequence));
            return Ok(true);
        }
        if !self.is_new_frame(&frame) {
            let Some(image) = self.image.as_ref() else {
                return Ok(false);
            };
            if !image.banded
                || ViewportImage::bands_fit(
                    bounds,
                    window.scale_factor(),
                    image.width,
                    image.height,
                )
            {
                return image.paint(bounds, window, frame.pixels);
            }
        }
        let Some(pixels) = frame.pixels else {
            self.cancel_pointer();
            self.drop_image(window);
            self.presented = Some((frame.document, frame.sequence));
            return Ok(false);
        };
        let previous = self.image.as_ref().filter(|_| {
            self.presented
                .is_some_and(|(document, _)| document == frame.document)
        });
        let image = ViewportImage::new(&frame, bounds, window, previous)?;
        let result = image.paint(bounds, window, Some(pixels));
        if !matches!(result, Ok(true)) {
            image.release_replaced(previous, window);
            return result;
        }
        if let Some(old) = self.image.replace(image) {
            old.release_replaced(self.image.as_ref(), window);
        }
        self.presented = Some((frame.document, frame.sequence));
        Ok(true)
    }

    pub fn focus_page(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn update_editor(
        &mut self,
        document: Option<RendererDocumentLifecycleIdentity>,
        editor: Option<RendererViewportEditor>,
        ack: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.document = document;
        if self.activity.is_some_and(|activity| activity.focused)
            && self.text_input.refresh(document, editor, ack)
        {
            window.invalidate_character_coordinates();
            cx.notify();
        }
    }

    fn apply_text_edit(&mut self, action: RendererViewportEditAction) -> bool {
        if let Some(edit) = self.text_input.edit(action) {
            self.send(TabCommand::Edit(edit));
            true
        } else {
            false
        }
    }

    fn finish_composition(&mut self) {
        if self
            .text_input
            .editor()
            .is_some_and(|editor| editor.marked.is_some())
        {
            self.apply_text_edit(RendererViewportEditAction::Finish);
        }
        self.text_input.clear();
    }

    fn window_rect(&self, rect: [f32; 4]) -> Option<Bounds<Pixels>> {
        let bounds = self.bounds?;
        let viewport = self.viewport?;
        let sx = f32::from(bounds.size.width) / viewport.inner_width as f32;
        let sy = f32::from(bounds.size.height) / viewport.inner_height as f32;
        Some(Bounds::new(
            point(
                bounds.origin.x + px(rect[0] * sx),
                bounds.origin.y + px(rect[1] * sy),
            ),
            size(px(rect[2] * sx), px(rect[3] * sy)),
        ))
    }

    fn sync_activity(&mut self, window: &Window) {
        let activity = DocumentActivity::new(
            window.is_window_active() && self.focus.is_focused(window),
            true,
        );
        if self.activity != Some(activity) {
            self.activity = Some(activity);
            self.send(TabCommand::Activity(activity));
        }
    }

    fn send(&self, command: TabCommand) {
        if matches!(
            command,
            TabCommand::Pointer(_)
                | TabCommand::PointerPosition { .. }
                | TabCommand::Wheel(_)
                | TabCommand::Key(_)
                | TabCommand::InsertText(_)
                | TabCommand::Edit(_)
        ) {
            self.last_input.set(std::time::Instant::now());
        }
        if let Some(commands) = self.commands.as_ref() {
            let _ = commands.send(command);
        }
    }

    fn cancel_pointer(&mut self) {
        if std::mem::take(&mut self.buttons) != 0
            && let Some((document, _)) = self.presented
        {
            self.send(TabCommand::CancelPointer {
                document,
                viewport_revision: self.revision,
            });
        }
    }

    /// Whether two surfaces lay the page out identically. The window's screen
    /// position is left out: it moves every time the window moves, and a page
    /// that relaid out and threw away its frames for that would shake.
    fn same_layout(a: &ViewportSurface, b: &ViewportSurface) -> bool {
        a.inner_width == b.inner_width
            && a.inner_height == b.inner_height
            && a.outer_width == b.outer_width
            && a.outer_height == b.outer_height
            && a.device_pixel_ratio == b.device_pixel_ratio
            && a.screen_width == b.screen_width
            && a.screen_height == b.screen_height
            && a.screen_avail_width == b.screen_avail_width
            && a.screen_avail_height == b.screen_avail_height
            && a.screen_orientation == b.screen_orientation
            && a.emulated_view == b.emulated_view
    }

    fn measure(&mut self, bounds: Bounds<Pixels>, window: &Window, app: &App) -> bool {
        self.touch_region.set_bounds(bounds);
        let moved = self
            .bounds
            .replace(bounds)
            .is_some_and(|old| old.origin != bounds.origin);
        if self.commands.is_none() || bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return false;
        }
        let screen = window.display(app).map(|display| display.bounds());
        let outer = window.bounds();
        let width = f64::from(f32::from(bounds.size.width));
        let height = f64::from(f32::from(bounds.size.height));
        let mut surface = ViewportSurface {
            inner_width: (width / self.zoom).round().max(1.) as u32,
            inner_height: (height / self.zoom).round().max(1.) as u32,
            outer_width: f32::from(outer.size.width).round().max(1.) as u32,
            outer_height: f32::from(outer.size.height).round().max(1.) as u32,
            device_pixel_ratio: f64::from(window.scale_factor()) * self.zoom,
            window_x: f32::from(outer.origin.x).round() as i32,
            window_y: f32::from(outer.origin.y).round() as i32,
            ..ViewportSurface::default()
        };
        if let Some(screen) = screen {
            surface.screen_width = f32::from(screen.size.width).round() as u32;
            surface.screen_height = f32::from(screen.size.height).round() as u32;
            surface.screen_avail_width = surface.screen_width;
            surface.screen_avail_height = surface.screen_height;
        }
        if self.viewport != Some(surface) {
            // Only the window's place on screen moved. That is not a layout
            // input: the page keeps its layout and the frames it has drawn,
            // so it gets the new position without a new revision.
            if self.viewport.is_some_and(|current| Self::same_layout(&current, &surface)) {
                self.viewport = Some(surface);
                if self.pointer_over {
                    self.sync_pointer_position(window);
                }
                return false;
            }
            self.cancel_pointer();
            self.viewport = Some(surface);
            self.revision += 1;
            self.presented = None;
            self.frame_scroll = None;
            self.async_scroll = None;
            if let Some(compositor) = self.compositor.as_mut() {
                compositor.handle.resize(aries_compositor::Size::new(
                    surface.inner_width as f32,
                    surface.inner_height as f32,
                ));
            }
            self.send(TabCommand::Viewport {
                surface,
                revision: self.revision,
                pointer_position: self.pointer_position(window),
            });
            return true;
        } else if moved && self.pointer_over {
            self.sync_pointer_position(window);
        }
        false
    }

    fn viewport_input_position(
        &self,
        point: Point<Pixels>,
    ) -> Option<(RendererDocumentLifecycleIdentity, (f64, f64))> {
        let (document, _) = self.presented?;
        let compositor_drawing = self.compositor.as_ref().is_some_and(|compositor| compositor.is_drawing());
        if self.document != Some(document) || (self.image.is_none() && !compositor_drawing) {
            return None;
        }
        Some((document, self.css_point(point)?))
    }

    pub(crate) fn css_point(&self, point: Point<Pixels>) -> Option<(f64, f64)> {
        let bounds = self.bounds?;
        let surface = self.viewport?;
        if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) {
            return None;
        }
        Some((
            f64::from((point.x - bounds.origin.x) / bounds.size.width)
                * f64::from(surface.inner_width),
            f64::from((point.y - bounds.origin.y) / bounds.size.height)
                * f64::from(surface.inner_height),
        ))
    }

    fn set_pointer_over(&mut self, over: bool, window: &Window) {
        if self.pointer_over != over {
            self.pointer_over = over;
            self.sync_pointer_position(window);
        }
    }

    fn sync_pointer_position(&self, window: &Window) {
        self.send(TabCommand::PointerPosition {
            viewport_revision: self.revision,
            position: self.pointer_position(window),
        });
    }

    fn pointer_position(&self, window: &Window) -> Option<(f64, f64)> {
        if self.pointer_over {
            self.css_point(window.mouse_position())
        } else {
            None
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::Pressed);
        self.focus_page(window, cx);
        self.sync_activity(window);
        // Overlay scrollbars belong to the compositor: a press on one drags
        // or pages there, and the page does not see it.
        if event.button == MouseButton::Left
            && let Some(position) = self.css_point(event.position)
            && let Some(compositor) = self.compositor.as_mut().filter(|compositor| compositor.is_drawing())
            && compositor.over_scrollbar(position)
        {
            compositor.drag = true;
            compositor.input(aries_compositor::InputEvent::Pointer {
                phase: aries_compositor::scroll::PointerPhase::Down,
                position: aries_compositor::Point::new(position.0 as f32, position.1 as f32),
                button: 0,
            });
            cx.notify();
            return;
        }
        if let Some((document, position)) = self.viewport_input_position(event.position) {
            let (button, mask) = mouse_button(event.button);
            self.buttons |= mask;
            self.send(TabCommand::Pointer(RendererViewportPointerInput {
                document,
                viewport_revision: self.revision,
                event: "mousedown",
                position,
                button,
                buttons: self.buttons,
                click_count: event.click_count as i32,
                modifiers: modifiers(event.modifiers),
            }));
            if event.button == MouseButton::Right {
                let (reply, target) = oneshot::channel();
                self.send(TabCommand::Inspect {
                    x: position.0,
                    y: position.1,
                    reply,
                });
                cx.emit(SurfaceEvent::ContextMenu {
                    position: event.position,
                    target: Rc::new(std::cell::RefCell::new(Some(target))),
                });
            }
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some(compositor) = self.compositor.as_mut().filter(|compositor| compositor.drag) {
            compositor.drag = false;
            let position = self.css_point(event.position).unwrap_or_default();
            if let Some(compositor) = self.compositor.as_ref() {
                compositor.input(aries_compositor::InputEvent::Pointer {
                    phase: aries_compositor::scroll::PointerPhase::Up,
                    position: aries_compositor::Point::new(position.0 as f32, position.1 as f32),
                    button: 0,
                });
            }
            return;
        }
        let (button, mask) = mouse_button(event.button);
        if self.buttons & mask == 0 {
            return;
        }
        if let Some((document, position)) = self.viewport_input_position(event.position) {
            self.buttons &= !mask;
            self.send(TabCommand::Pointer(RendererViewportPointerInput {
                document,
                viewport_revision: self.revision,
                event: "mouseup",
                position,
                button,
                buttons: self.buttons,
                click_count: event.click_count as i32,
                modifiers: modifiers(event.modifiers),
            }));
        } else {
            self.cancel_pointer();
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.pointer_over = true;
        if let Some(position) = self.css_point(event.position)
            && let Some(compositor) = self.compositor.as_ref().filter(|compositor| compositor.is_drawing())
        {
            let dragging = compositor.drag;
            if dragging || compositor.over_scrollbar(position) {
                compositor.input(aries_compositor::InputEvent::Pointer {
                    phase: aries_compositor::scroll::PointerPhase::Move,
                    position: aries_compositor::Point::new(position.0 as f32, position.1 as f32),
                    button: -1,
                });
                cx.notify();
            }
            if dragging {
                return;
            }
        }
        if let Some((document, position)) = self.viewport_input_position(event.position) {
            self.send(TabCommand::Pointer(RendererViewportPointerInput {
                document,
                viewport_revision: self.revision,
                event: "mousemove",
                position,
                button: -1,
                buttons: self.buttons,
                click_count: 0,
                modifiers: modifiers(event.modifiers),
            }));
        }
    }

    fn wheel(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        use RendererViewportWheelPhase as Phase;
        let Some((document, position)) = self.viewport_input_position(event.position) else {
            return;
        };
        let phase = match event.touch_phase {
            TouchPhase::Started => Phase::Started,
            TouchPhase::Moved
                if self
                    .wheel_route
                    .is_some_and(|route| route.document == document && route.phased) =>
            {
                Phase::Moved
            }
            // GPUI also represents unphased mouse wheels as Moved.
            TouchPhase::Moved => Phase::Unspecified,
            TouchPhase::Ended | TouchPhase::Cancelled => return,
        };
        let route = WheelRoute {
            document,
            viewport_revision: self.revision,
            phased: matches!(phase, Phase::Started | Phase::Moved),
        };
        self.wheel_route = Some(route);
        if self.compositor_wheel(route, Some(position), event, phase) {
            cx.notify();
            cx.stop_propagation();
            return;
        }
        self.send_wheel(route, Some(position), event, phase);
        self.predict_scroll(document, event);
        cx.notify();
        cx.stop_propagation();
    }

    fn finish_wheel(&mut self, event: &ScrollWheelEvent) {
        use RendererViewportWheelPhase as Phase;
        let phase = match event.touch_phase {
            TouchPhase::Ended => Phase::Ended,
            TouchPhase::Cancelled => Phase::Cancelled,
            TouchPhase::Started | TouchPhase::Moved => return,
        };
        let Some(route) = self.wheel_route.take() else {
            return;
        };
        let position = self
            .viewport_input_position(event.position)
            .filter(|(document, _)| {
                *document == route.document
                    && self.revision == route.viewport_revision
                    && self
                        .bounds
                        .is_some_and(|bounds| bounds.contains(&event.position))
            })
            .map(|(_, position)| position);
        if self.compositor_wheel(route, position, event, phase) {
            return;
        }
        self.send_wheel(route, position, event, phase);
    }

    /// Hands a wheel event to the compositor, which scrolls at once and then
    /// says whether the page must still see it (`drain_compositor_events`).
    /// False when the compositor does not draw this page.
    fn compositor_wheel(
        &mut self,
        route: WheelRoute,
        position: Option<(f64, f64)>,
        event: &ScrollWheelEvent,
        phase: RendererViewportWheelPhase,
    ) -> bool {
        use RendererViewportWheelPhase as Phase;
        let zoom = self.zoom;
        let buttons = self.buttons;
        let Some(compositor) = self.compositor.as_mut().filter(|compositor| compositor.is_drawing()) else {
            return false;
        };
        let delta = if position.is_some() {
            let delta = event.delta.pixel_delta(px(40.));
            (-f64::from(f32::from(delta.x)) / zoom, -f64::from(f32::from(delta.y)) / zoom)
        } else {
            (0., 0.)
        };
        let input = RendererViewportWheelInput {
            document: route.document,
            viewport_revision: route.viewport_revision,
            position: position.unwrap_or_default(),
            buttons,
            delta,
            modifiers: modifiers(event.modifiers),
            phase,
            precise: event.delta.precise(),
        };
        compositor.pending_wheels.push_back(input);
        let at = position.unwrap_or_default();
        compositor.input(aries_compositor::InputEvent::Wheel {
            position: aries_compositor::Point::new(at.0 as f32, at.1 as f32),
            delta: aries_compositor::Point::new(delta.0 as f32, delta.1 as f32),
            precise: event.delta.precise(),
            phase: match phase {
                Phase::Unspecified => aries_compositor::scroll::WheelPhase::None,
                Phase::Started => aries_compositor::scroll::WheelPhase::Began,
                Phase::Moved => aries_compositor::scroll::WheelPhase::Changed,
                Phase::Ended | Phase::Cancelled => aries_compositor::scroll::WheelPhase::Ended,
            },
            modifiers: modifiers(event.modifiers),
        });
        self.last_input.set(std::time::Instant::now());
        true
    }

    /// What the compositor reports: scroll offsets and animation events for
    /// the page, and the input it did not handle alone.
    fn drain_compositor_events(&mut self) {
        use aries_compositor::{CompositorEvent, Forward};
        let Some(compositor) = self.compositor.as_mut() else {
            return;
        };
        let events = compositor.take_events();
        let document = compositor.document;
        let mut commands = Vec::new();
        let mut animation_events = Vec::new();
        for event in events {
            match event {
                CompositorEvent::Scroll(report) => {
                    if let Some(document) = document {
                        if report.layer.0 == 0 {
                            // Straight to the page's next rendering opportunity.
                            aries_core::post_compositor_root_scroll(
                                document,
                                (f64::from(report.offset.x), f64::from(report.offset.y)),
                            );
                        }
                        let command = TabCommand::CompositorScroll {
                            document,
                            layer: report.layer.0,
                            offset: (f64::from(report.offset.x), f64::from(report.offset.y)),
                        };
                        // Only the newest offset of a scroller matters: older
                        // ones in the same batch would each fire `scroll` and
                        // run scroll-linked work for a position that is gone.
                        let older = commands.iter().position(|queued| {
                            matches!(queued, TabCommand::CompositorScroll { layer, .. } if *layer == report.layer.0)
                        });
                        match older {
                            Some(index) => commands[index] = command,
                            None => commands.push(command),
                        }
                    }
                }
                CompositorEvent::Animation(event) => animation_events.push(event),
                CompositorEvent::Forward { event: aries_compositor::InputEvent::Wheel { .. }, forward } => {
                    if let Some(input) = compositor.pending_wheels.pop_front() {
                        commands.push(match forward {
                            Forward::Full => TabCommand::Wheel(input),
                            Forward::DispatchOnly => TabCommand::CompositorWheel(input),
                        });
                    }
                }
                CompositorEvent::Forward { event: aries_compositor::InputEvent::Key { .. }, forward } => {
                    if let Some((key, modifiers)) = compositor.pending_keys.pop_front()
                        && forward == Forward::Full
                    {
                        for event in ["keydown", "keyup"] {
                            commands.push(TabCommand::Key(KeyInput {
                                event,
                                key: key.key.to_owned(),
                                code: key.key.to_owned(),
                                text: None,
                                repeat: false,
                                modifiers,
                            }));
                        }
                    }
                }
                // The compositor left this touch move to the page (a non-passive listener, or
                // content it cannot scroll): the page scrolls by the same amount.
                CompositorEvent::Forward {
                    event:
                        aries_compositor::InputEvent::Touch {
                            phase: aries_compositor::scroll::TouchPhase::Moved,
                            position,
                            delta,
                            ..
                        },
                    forward: Forward::Full,
                } => {
                    if let Some(document) = document {
                        commands.push(TabCommand::Wheel(RendererViewportWheelInput {
                            document,
                            viewport_revision: self.revision,
                            position: (f64::from(position.x), f64::from(position.y)),
                            buttons: self.buttons,
                            delta: (f64::from(delta.x), f64::from(delta.y)),
                            modifiers: 0,
                            phase: RendererViewportWheelPhase::Unspecified,
                            precise: true,
                        }));
                    }
                }
                CompositorEvent::Forward { .. } => {}
                CompositorEvent::CommitRejected { epoch, reason } => {
                    eprintln!("Aries: compositor refused layer tree {epoch}: {reason:?}");
                }
                CompositorEvent::Committed { .. } => {}
            }
        }
        if !animation_events.is_empty() {
            commands.push(TabCommand::CompositorAnimationEvents(animation_events));
        }
        for command in commands {
            self.send(command);
        }
    }

    fn send_wheel(
        &self,
        route: WheelRoute,
        position: Option<(f64, f64)>,
        event: &ScrollWheelEvent,
        phase: RendererViewportWheelPhase,
    ) {
        let delta = if position.is_some() {
            let delta = event.delta.pixel_delta(px(40.));
            (
                -f64::from(f32::from(delta.x)) / self.zoom,
                -f64::from(f32::from(delta.y)) / self.zoom,
            )
        } else {
            (0., 0.)
        };
        self.send(TabCommand::Wheel(RendererViewportWheelInput {
            document: route.document,
            viewport_revision: route.viewport_revision,
            position: position.unwrap_or_default(),
            buttons: self.buttons,
            delta,
            modifiers: modifiers(event.modifiers),
            phase,
            precise: event.delta.precise(),
        }));
    }

    fn cancel_wheel(&mut self) {
        if let Some(compositor) = self.compositor.as_ref().filter(|compositor| compositor.is_drawing()) {
            compositor.input(aries_compositor::InputEvent::Wheel {
                position: aries_compositor::Point::ZERO,
                delta: aries_compositor::Point::ZERO,
                precise: true,
                phase: aries_compositor::scroll::WheelPhase::Ended,
                modifiers: 0,
            });
        }
        if let Some(route) = self.wheel_route.take() {
            self.send(TabCommand::Wheel(RendererViewportWheelInput {
                document: route.document,
                viewport_revision: route.viewport_revision,
                position: (0., 0.),
                buttons: self.buttons,
                delta: (0., 0.),
                modifiers: 0,
                phase: RendererViewportWheelPhase::Cancelled,
                precise: false,
            }));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let composing = self
            .text_input
            .editor()
            .is_some_and(|editor| editor.marked.is_some());
        if composing {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.apply_text_edit(RendererViewportEditAction::Cancel);
                    cx.stop_propagation();
                    return;
                }
                "enter" => return,
                _ => {}
            }
        }
        let primary = if cfg!(target_os = "macos") {
            event.keystroke.modifiers.platform
        } else {
            event.keystroke.modifiers.control
        };
        if primary && !event.keystroke.modifiers.alt {
            match (event.keystroke.key.as_str(), self.document) {
                ("c", Some(document)) => {
                    let (reply, text) = oneshot::channel();
                    self.send(TabCommand::Copy { document, reply });
                    cx.spawn_in(window, async move |_, cx| {
                        if let Ok(Some(text)) = text.await {
                            let _ = cx.update(|_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text))
                            });
                        }
                    })
                    .detach();
                }
                ("v", _) if self.text_input.editor().is_some() => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.apply_text_edit(RendererViewportEditAction::Paste { text });
                    }
                }
                _ => {
                    self.key("keydown", &event.keystroke, event.is_held, None);
                    return;
                }
            }
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        let keystroke = &event.keystroke;
        // With no key listener and no focused text control, scroll keys go
        // to the compositor; it sends them on to the page when it cannot scroll.
        if !composing
            && self.text_input.editor().is_none()
            && let Some(compositor) = self.compositor.as_mut().filter(|compositor| compositor.is_drawing())
            && let Some((key, pending)) = compositor.scroll_key(keystroke.key.as_str(), modifiers(keystroke.modifiers))
        {
            compositor.pending_keys.push_back((pending, modifiers(keystroke.modifiers)));
            compositor.input(aries_compositor::InputEvent::Key { key, modifiers: modifiers(keystroke.modifiers) });
            self.last_input.set(std::time::Instant::now());
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let text = if !composing && keystroke.modifiers.is_subset_of(&Modifiers::shift()) {
            keystroke
                .key_char
                .as_deref()
                .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
        } else {
            None
        };
        self.key("keydown", keystroke, event.is_held, text);
        if text.is_some() || keystroke.key == "enter" {
            // The renderer owns the default text action for this key.
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn drop_files(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((document, position)) = self.viewport_input_position(window.mouse_position()) {
            self.send(TabCommand::DropFiles {
                document,
                position,
                paths: paths.paths().to_vec(),
                modifiers: modifiers(window.modifiers()),
            });
            cx.stop_propagation();
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.key("keyup", &event.keystroke, false, None);
    }

    fn key(&self, event: &'static str, keystroke: &Keystroke, repeat: bool, text: Option<&str>) {
        let (key, code) = dom_key(keystroke);
        self.send(TabCommand::Key(KeyInput {
            event,
            key,
            code,
            text: text.map(str::to_owned),
            repeat,
            modifiers: modifiers(keystroke.modifiers),
        }));
    }
}

impl Render for AriesSurface {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let surface = cx.entity();
        let focus = self.focus.clone();
        let cursor = self
            .output
            .as_ref()
            .and_then(|output| output.cursor())
            .filter(|cursor| {
                self.viewport.is_some()
                    && Some(cursor.document) == self.document
                    && cursor.viewport_revision == self.revision
            })
            .map_or(CursorStyle::Arrow, native_cursor);
        let mut content = div()
            .id("aries-surface")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(0xffffff))
            .track_focus(&self.focus)
            .cursor(cursor)
            .on_hover(cx.listener(|surface, &over, window, _| {
                surface.set_pointer_over(over, window);
            }))
            .on_mouse_exit(cx.listener(|surface, _, window, _| {
                surface.set_pointer_over(false, window);
            }))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll_wheel(cx.listener(Self::wheel))
            .on_drop(cx.listener(Self::drop_files))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up));
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            content = content
                .on_mouse_down(button, cx.listener(Self::mouse_down))
                .on_mouse_up(button, cx.listener(Self::mouse_up))
                .on_mouse_up_out(button, cx.listener(Self::mouse_up));
        }
        content.child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    let wheel_surface = surface.downgrade();
                    // End and Cancel still belong to this viewport when the
                    // pointer or the last painted frame leaves its hitbox.
                    window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture
                            && matches!(
                                event.touch_phase,
                                TouchPhase::Ended | TouchPhase::Cancelled
                            )
                            && let Some(surface) = wheel_surface.upgrade()
                        {
                            surface.update(cx, |surface, _| surface.finish_wheel(event));
                        }
                    });
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(bounds, surface.clone()),
                        cx,
                    );
                    surface.update(cx, |surface, cx| {
                        if surface.measure(bounds, window, cx) {
                            surface.request_display_tick(window, cx);
                        }
                        if let Err(error) = surface.paint_image(bounds, window) {
                            eprintln!("Could not paint browser viewport: {error:#}");
                        }
                        if let Some(editor) = surface.text_input.editor() {
                            for (_, rect) in &editor.mark_rects {
                                if let Some(rect) = surface.window_rect(*rect) {
                                    window.paint_quad(
                                        PaintQuad::new(Bounds::new(
                                            point(rect.left(), rect.bottom() - px(1.)),
                                            size(rect.size.width, px(1.)),
                                        ))
                                        .background(rgb(0x267859)),
                                    );
                                }
                            }
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    }
}

fn native_cursor(cursor: aries_core::RendererViewportCursor) -> CursorStyle {
    use RendererViewportCursorKind as Kind;
    match cursor.kind {
        Kind::Pointer => CursorStyle::PointingHand,
        Kind::Text => CursorStyle::IBeam,
        Kind::VerticalText => CursorStyle::IBeamCursorForVerticalLayout,
        Kind::Crosshair | Kind::Cell => CursorStyle::Crosshair,
        Kind::Grab => CursorStyle::OpenHand,
        Kind::Grabbing => CursorStyle::ClosedHand,
        Kind::Alias => CursorStyle::DragLink,
        Kind::Copy => CursorStyle::DragCopy,
        Kind::ContextMenu => CursorStyle::ContextualMenu,
        Kind::NotAllowed | Kind::NoDrop => CursorStyle::OperationNotAllowed,
        Kind::EResize => CursorStyle::ResizeRight,
        Kind::NResize => CursorStyle::ResizeUp,
        Kind::NeResize => CursorStyle::ResizeUpRight,
        Kind::NwResize => CursorStyle::ResizeUpLeft,
        Kind::SResize => CursorStyle::ResizeDown,
        Kind::SeResize => CursorStyle::ResizeDownRight,
        Kind::SwResize => CursorStyle::ResizeDownLeft,
        Kind::WResize => CursorStyle::ResizeLeft,
        Kind::EwResize => CursorStyle::ResizeLeftRight,
        Kind::NsResize => CursorStyle::ResizeUpDown,
        Kind::NeswResize => CursorStyle::ResizeUpRightDownLeft,
        Kind::NwseResize => CursorStyle::ResizeUpLeftDownRight,
        Kind::ColResize => CursorStyle::ResizeColumn,
        Kind::RowResize => CursorStyle::ResizeRow,
        // The platform API only exposes a subset of CSS cursor keywords.
        Kind::Auto
        | Kind::Default
        | Kind::None
        | Kind::Help
        | Kind::Progress
        | Kind::Wait
        | Kind::Move
        | Kind::AllScroll
        | Kind::ZoomIn
        | Kind::ZoomOut => CursorStyle::Arrow,
    }
}

impl EntityInputHandler for AriesSurface {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        self.text_input.text(range, adjusted)
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let editor = self.text_input.editor()?;
        Some(UTF16Selection {
            range: editor.selection.clone(),
            reversed: editor.reversed,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.text_input.editor()?.marked.clone()
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.apply_text_edit(RendererViewportEditAction::Finish);
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        if !self.apply_text_edit(RendererViewportEditAction::Commit {
            range,
            text: text.to_owned(),
        }) {
            self.send(TabCommand::InsertText(text.to_owned()));
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        let action = if text.is_empty() {
            RendererViewportEditAction::Cancel
        } else {
            RendererViewportEditAction::Compose {
                range,
                text: text.to_owned(),
                selection,
            }
        };
        self.apply_text_edit(action);
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let editor = self.text_input.editor()?;
        let rect = editor
            .mark_rects
            .iter()
            .find(|(index, _)| *index == range.start)
            .map(|(_, rect)| *rect)
            .or(editor.caret_rect)?;
        self.window_rect(rect)
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let editor = self.text_input.editor()?;
        for (index, rect) in &editor.mark_rects {
            if self.window_rect(*rect)?.contains(&point) {
                return Some(*index);
            }
        }
        self.window_rect(editor.caret_rect?)?
            .contains(&point)
            .then_some(editor.selection.end)
    }
}

fn mouse_button(button: MouseButton) -> (i32, i32) {
    match button {
        MouseButton::Left => (0, 1),
        MouseButton::Middle => (1, 4),
        MouseButton::Right => (2, 2),
        _ => (-1, 0),
    }
}

fn modifiers(modifiers: Modifiers) -> u8 {
    u8::from(modifiers.alt)
        | u8::from(modifiers.control) << 1
        | u8::from(modifiers.platform) << 2
        | u8::from(modifiers.shift) << 3
}

fn dom_key(keystroke: &Keystroke) -> (String, String) {
    let name = keystroke.key.as_str();
    let standard = match name {
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "enter" => "Enter",
        "escape" => "Escape",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "tab" => "Tab",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "space" => return (" ".to_owned(), "Space".to_owned()),
        _ => {
            let code = if name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic() {
                format!("Key{}", name.to_ascii_uppercase())
            } else if name.len() == 1 && name.as_bytes()[0].is_ascii_digit() {
                format!("Digit{name}")
            } else {
                "Unidentified".to_owned()
            };
            return (
                keystroke
                    .key_char
                    .clone()
                    .unwrap_or_else(|| name.to_owned()),
                code,
            );
        }
    };
    (standard.to_owned(), standard.to_owned())
}

#[cfg(test)]
mod tests {
    use gpui::{ScrollDelta, TestAppContext, VisualTestContext};
    use aries_core::{
        PageId,
        page::{
            RendererDocumentToken, RendererFrameToken, RendererLifecycleEpoch, ViewportBuffers,
        },
    };

    use super::*;

    fn test_document() -> RendererDocumentLifecycleIdentity {
        let page_id = PageId::new_for_testing(1);
        RendererDocumentLifecycleIdentity {
            frame: RendererFrameToken { page_id },
            document: RendererDocumentToken::new_for_testing(page_id, 1),
            epoch: RendererLifecycleEpoch(0),
        }
    }

    #[test]
    fn printable_text_is_forwarded_with_keydown() -> anyhow::Result<()> {
        let mut app = TestAppContext::single();
        let handle = app.open_window(size(px(160.), px(120.)), AriesSurface::new);
        let mut cx = VisualTestContext::from_window(handle.into(), &app);
        let (commands, mut received) = mpsc::unbounded_channel();
        handle.update(&mut cx, |surface, window, cx| {
            surface.commands = Some(commands);
            surface.focus_page(window, cx);
        })?;
        cx.update(|window, cx| window.draw(cx).clear(cx));

        for (keystroke, expected) in [("a", "a"), ("shift-a", "A")] {
            cx.simulate_keystrokes(keystroke);
            let keyboard: Vec<_> = std::iter::from_fn(|| received.try_recv().ok())
                .filter(|command| {
                    matches!(
                        command,
                        TabCommand::Key(_) | TabCommand::InsertText(_) | TabCommand::Edit(_)
                    )
                })
                .collect();
            assert!(
                matches!(
                    keyboard.as_slice(),
                    [TabCommand::Key(input)] if input.event == "keydown"
                        && input.text.as_deref() == Some(expected)
                ),
                "a printable keystroke must carry its default text in one command"
            );
        }

        handle.update(&mut cx, |surface, window, cx| {
            surface.replace_text_in_range(None, "你", window, cx);
        })?;
        assert!(matches!(received.try_recv(), Ok(TabCommand::InsertText(text)) if text == "你"));
        Ok(())
    }

    #[test]
    fn viewport_resize_repaints_the_same_frame_without_scaling_bands() -> anyhow::Result<()> {
        let mut app = TestAppContext::single();
        let original = size(px(64.), px(512.));
        let resized = size(px(96.), px(768.));
        let handle = app.open_window(resized, AriesSurface::new);
        let mut cx = VisualTestContext::from_window(handle.into(), &app);
        let document = test_document();
        let (surface, viewport) = handle.update(&mut cx, |surface, window, cx| {
            let viewport = ViewportSurface {
                inner_width: 64,
                inner_height: 512,
                device_pixel_ratio: f64::from(window.scale_factor()),
                ..Default::default()
            };
            surface.document = Some(document);
            surface.viewport = Some(viewport);
            (cx.entity(), viewport)
        })?;
        let layout = ViewportBuffers::layout_for(viewport)?;
        let pixels = Rc::new(vec![255; layout.byte_len]);
        let versions = Rc::new(vec![
            1;
            layout.height.div_ceil(VIEWPORT_BAND_HEIGHT) as usize
        ]);

        for (draw_size, ready, banded) in [
            (original, true, true),
            (resized, false, true),
            (resized, true, false),
        ] {
            let (surface, pixels, versions) = (surface.clone(), pixels.clone(), versions.clone());
            cx.draw(Point::default(), draw_size, |_, _| {
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        surface.update(cx, |surface, _| {
                            if ready {
                                let frame = ViewportFrameRef {
                                    document,
                                    viewport_revision: surface.revision,
                                    sequence: 1,
                                    layout,
                                    pixels: Some(pixels.as_slice()),
                                    band_versions: versions.as_slice(),
                                    scroll_offset: (0., 0.),
                                    scroll_range: None,
                                    gpu_layers: &[],
                                    gpu_overlays: &[],
                                    gpu_image: None,
                                    compositor: None,
                                };
                                assert!(surface.paint_ready_image(frame, bounds, window).unwrap());
                            } else {
                                surface.paint_image(bounds, window).unwrap();
                            }
                            let image = surface.image.as_ref().unwrap();
                            assert_eq!(image.banded, banded);
                            let expected_size = original;
                            assert_eq!(image.paint_bounds(bounds, window).size, expected_size);
                            assert_eq!(surface.presented, Some((document, 1)));
                        });
                    },
                )
                .size_full()
            });
        }
        Ok(())
    }

    #[test]
    fn pixel_wheel_uses_platform_phases_only_after_started() -> anyhow::Result<()> {
        use RendererViewportWheelPhase as Phase;

        let mut app = TestAppContext::single();
        let handle = app.open_window(size(px(160.), px(120.)), AriesSurface::new);
        let mut cx = VisualTestContext::from_window(handle.into(), &app);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let (commands, mut received) = mpsc::unbounded_channel();
        let document = test_document();
        handle.update(&mut cx, |surface, _, _| -> anyhow::Result<()> {
            surface.commands = Some(commands);
            surface.document = Some(document);
            surface.presented = Some((document, 1));
            surface.viewport = Some(ViewportSurface {
                inner_width: 160,
                inner_height: 120,
                ..Default::default()
            });
            surface.image = Some(ViewportImage {
                width: 1,
                height: 1,
                banded: false,
                background: 0x00ff_ffff,
                bands: vec![ViewportBandImage {
                    start: 0,
                    end: 1,
                    version: 1,
                    texture: Rc::new(BgraImage::new(size(1_u32.into(), 1_u32.into()))?),
                }],
            });
            Ok(())
        })??;

        for (touch_phase, x, phase) in [
            (TouchPhase::Moved, 16., Phase::Unspecified),
            (TouchPhase::Started, 16., Phase::Started),
            (TouchPhase::Moved, 16., Phase::Moved),
            (TouchPhase::Ended, 200., Phase::Ended),
            (TouchPhase::Moved, 16., Phase::Unspecified),
        ] {
            cx.simulate_event(ScrollWheelEvent {
                position: point(px(x), px(16.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-12.))),
                modifiers: Modifiers::default(),
                touch_phase,
            });
            let input = std::iter::from_fn(|| received.try_recv().ok())
                .find_map(|command| match command {
                    TabCommand::Wheel(input) => Some(input),
                    _ => None,
                })
                .expect("the viewport must forward the wheel sample");
            assert_eq!(input.phase, phase);
            assert!(input.precise);
            assert_eq!(input.document, document);
            if phase == Phase::Ended {
                assert_eq!(input.delta, (0., 0.), "End reached outside the hitbox");
            } else {
                assert_eq!(input.delta, (0., 12.));
            }
        }
        Ok(())
    }
}
