use std::sync::Arc;

use aries_input::{InputModifiers, Point, ScrollAction};
use aries_layout::{LayoutFlushReason, PaintCaptureRequest, PaintSnapshot};
use aries_page_types::ViewportSurface;
use tokio::sync::{Notify, watch};

use super::{
    PageVm, RendererDocumentLifecycleIdentity, RendererInputDispatchOutcome,
    RendererScreencastPaintSession, RendererVisualStateToken,
};
use crate::layout_renderer::layout_viewport_for_surface;
use crate::native_bridge::LayoutPublicationRequest;

pub use style::values::specified::ui::CursorKind as RendererViewportCursorKind;

/// The resolved native cursor keyword for the current viewport pointer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RendererViewportCursor {
    pub document: RendererDocumentLifecycleIdentity,
    pub viewport_revision: u64,
    pub kind: RendererViewportCursorKind,
}

/// Owned input for presenting one version of a live viewport on another thread.
#[derive(Clone, Debug)]
pub struct RendererViewportFrame {
    pub document: RendererDocumentLifecycleIdentity,
    pub viewport_revision: u64,
    pub sequence: u64,
    pub editor: Option<RendererViewportEditor>,
    pub snapshot: Option<Arc<PaintSnapshot>>,
    /// Scroll offset of the main document's root scroller (x, y), in CSS px,
    /// as of this frame. The window side uses it for async (predicted) scrolling.
    pub scroll_offset: (f64, f64),
    /// Largest root scroll offset (x, y) in CSS px, from the document overflow
    /// extent minus the viewport. `None` when the paint produced no snapshot.
    pub scroll_range: Option<(f64, f64)>,
    /// Set when the compositor draws the page (`ARIES_COMPOSITOR` not `0`).
    /// The snapshot then covers the viewport plus an overscan band in
    /// document coordinates, starting at `origin`.
    pub compositor: Option<RendererCompositorFrame>,
}

/// What the compositor needs with a frame besides the snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct RendererCompositorFrame {
    /// Document position (CSS px) of the snapshot surface's top-left corner.
    pub origin: (f64, f64),
    /// Rectangles in document CSS pixels where a cancelable wheel or touch
    /// listener runs (`[x, y, width, height]`).
    pub blocking_wheel: Vec<[f32; 4]>,
    /// A cancelable wheel or touch listener on the window, the document, the
    /// root or the body: the page sees every wheel and touch scroll first.
    pub blocks_whole_page: bool,
    /// Keyboard scrolling may run on the compositor.
    pub keyboard_scroll: bool,
    /// A modal dialog is open: wheel and touch scrolls of the background page
    /// go to the page instead of the compositor.
    pub scroll_locked: bool,
    /// The page moved the root scroller itself since the last frame
    /// (`scrollTo`, a keyboard or anchor scroll). The compositor applies it once.
    pub scroll_request: Option<RendererCompositorScrollRequest>,
    /// Scroll anchor of the root: `(box key, top edge in document px)`. The
    /// compositor follows the box when layout moves it (see `ScrollProps::anchor`).
    pub scroll_anchor: Option<(u64, f32)>,
    /// Scroll anchors of the inner scroll containers:
    /// `(scroller layer key, anchor key, anchor top in the scroller's content px)`.
    pub inner_scroll_anchors: Vec<(u64, u64, f32)>,
    /// Transform and opacity animations the compositor runs.
    pub animations: Arc<[RendererCompositorAnimation]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RendererCompositorScrollRequest {
    pub id: u64,
    pub offset: (f64, f64),
    pub smooth: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RendererCompositorProperty {
    Transform,
    Opacity,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RendererCompositorValue {
    /// Box-local affine transform `[a, b, c, d, e, f]`, transform origin included.
    Transform([f64; 6]),
    Opacity(f32),
}

/// One animation the compositor runs, sampled from the page's own animation
/// model so its easing, keyframes and interpolation are exactly the page's.
#[derive(Clone, Debug, PartialEq)]
pub struct RendererCompositorAnimation {
    /// The same while the animation runs.
    pub id: u64,
    /// `aries_layout::paint_layer_key` of the animated element.
    pub layer_key: u64,
    pub property: RendererCompositorProperty,
    /// One iteration, sampled: `(progress 0..=1, value)`, linear in between.
    pub samples: Vec<(f32, RendererCompositorValue)>,
    /// Seconds.
    pub duration: f64,
    pub delay: f64,
    pub end_delay: f64,
    /// May be infinite.
    pub iterations: f64,
    pub iteration_start: f64,
    /// 0 normal, 1 reverse, 2 alternate, 3 alternate-reverse.
    pub direction: u8,
    /// 0 none, 1 forwards, 2 backwards, 3 both.
    pub fill: u8,
    pub playback_rate: f64,
    /// The animation's own current time when the frame was made (seconds).
    pub current_time: f64,
    pub paused: bool,
    /// How the effect combines with the effects below it on the same property
    /// of the same element: 0 replace, 1 add, 2 accumulate. Samples of an add
    /// or accumulate effect are relative to the neutral value (identity
    /// transform, zero opacity).
    pub composite: u8,
    /// Position in the element's effect stack for the property, lowest first
    /// (the composite order of `getAnimations()`).
    pub order: u32,
    /// Driven by a scroll offset instead of time (`scroll()`, `view()`,
    /// `animation-timeline`).
    pub timeline: Option<RendererCompositorTimeline>,
}

/// A scroll-driven timeline: local time is `scale * (offset - start) / (end - start)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RendererCompositorTimeline {
    /// Layer key of the scroller; 0 for the root scroller.
    pub scroller: u64,
    pub vertical: bool,
    pub start: f64,
    pub end: f64,
    pub scale: f64,
}

/// `ARIES_COMPOSITOR=0` keeps the old path: viewport snapshots, no layers.
pub fn compositor_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("ARIES_COMPOSITOR").map_or(true, |value| value != "0"))
}

/// Overscan above and below the viewport, in viewports, painted for the
/// compositor so fast scrolling has content ready.
const COMPOSITOR_OVERSCAN: f64 = 1.5;
/// Horizontal overscan, in viewports.
const COMPOSITOR_OVERSCAN_X: f64 = 0.5;

#[derive(Clone, Debug, PartialEq)]
pub struct RendererViewportEditor {
    pub target: u32,
    pub revision: u64,
    pub text: String,
    pub password: bool,
    pub text_start: usize,
    pub selection: std::ops::Range<usize>,
    pub reversed: bool,
    pub marked: Option<std::ops::Range<usize>>,
    pub caret_rect: Option<[f32; 4]>,
    pub mark_rects: Vec<(usize, [f32; 4])>,
}

pub struct RendererViewportEdit {
    pub document: RendererDocumentLifecycleIdentity,
    pub target: u32,
    pub revision: u64,
    pub sequence: u64,
    pub previous: Option<u64>,
    pub action: RendererViewportEditAction,
}

pub enum RendererViewportEditAction {
    Compose {
        range: Option<std::ops::Range<usize>>,
        text: String,
        selection: Option<std::ops::Range<usize>>,
    },
    Commit {
        range: Option<std::ops::Range<usize>>,
        text: String,
    },
    Paste {
        text: String,
    },
    Finish,
    Cancel,
}

pub struct RendererViewportEditReply {
    pub applied: bool,
    pub editor: Option<RendererViewportEditor>,
    /// Last frame published on this subscription before taking the editor snapshot.
    pub last_frame_sequence: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RendererViewportNavigation {
    pub url: url::Url,
    pub title: String,
    pub favicon_urls: Arc<[url::Url]>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

/// Latest navigation metadata for the Page's committed Document.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RendererPageNavigationState {
    pub document: RendererDocumentLifecycleIdentity,
    pub navigation: RendererViewportNavigation,
}

pub struct RendererViewportSubscription {
    pub surface: ViewportSurface,
    pub viewport_revision: u64,
    pub initial_pointer_position: Option<(f64, f64)>,
    pub updates: watch::Sender<Option<RendererViewportFrame>>,
    pub cursor: watch::Sender<Option<RendererViewportCursor>>,
    pub display_tick_requests: watch::Sender<Option<u64>>,
    pub resource_wake: Arc<Notify>,
}

/// Pointer input in CSS pixels for the displayed document and viewport.
#[derive(Clone, Copy, Debug)]
pub struct RendererViewportPointerInput {
    pub document: RendererDocumentLifecycleIdentity,
    pub viewport_revision: u64,
    pub position: (f64, f64),
    pub event: &'static str,
    pub button: i32,
    pub buttons: i32,
    pub click_count: i32,
    pub modifiers: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RendererViewportWheelPhase {
    /// A mouse wheel whose platform does not provide transaction phases.
    Unspecified,
    Started,
    Moved,
    Ended,
    Cancelled,
}

impl RendererViewportWheelPhase {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Ended | Self::Cancelled)
    }
}

/// A wheel event expressed in CSS pixels for a particular viewport revision.
#[derive(Clone, Copy, Debug)]
pub struct RendererViewportWheelInput {
    pub document: RendererDocumentLifecycleIdentity,
    pub viewport_revision: u64,
    pub position: (f64, f64),
    pub buttons: i32,
    pub delta: (f64, f64),
    pub modifiers: u8,
    pub phase: RendererViewportWheelPhase,
    pub precise: bool,
}

impl RendererViewportWheelInput {
    pub(crate) fn coalesce(&mut self, next: &Self) -> bool {
        if !matches!(
            self.phase,
            RendererViewportWheelPhase::Moved | RendererViewportWheelPhase::Unspecified
        ) || next.phase != self.phase
            || self.document != next.document
            || self.viewport_revision != next.viewport_revision
            || self.buttons != next.buttons
            || self.precise != next.precise
        {
            return false;
        }

        let mut scroll = self.scroll_action();
        if !scroll.coalesce(&next.scroll_action()) {
            return false;
        }
        self.delta = (scroll.delta_x, scroll.delta_y);
        true
    }

    fn scroll_action(&self) -> ScrollAction {
        ScrollAction {
            modifiers: InputModifiers::from_bits(self.modifiers),
            ..ScrollAction::pixels(
                Point::new(self.position.0, self.position.1),
                self.delta.0,
                self.delta.1,
            )
        }
    }
}

pub(super) struct ViewportFrameState {
    subscription: RendererViewportSubscription,
    painted: Option<RendererVisualStateToken>,
    paint_session: RendererScreencastPaintSession,
    sequence: u64,
    editing: crate::context_bootstrap::viewport_edit::ViewportEditing,
    pointer: Option<(f64, f64)>,
    sampled_pointer: Option<(f64, f64)>,
    pressed_pointer: Option<RendererViewportPointerInput>,
    /// Visual-state token saved when a frame went to the paint worker. The
    /// worker's frame is published with it once it comes back.
    async_token: Option<RendererVisualStateToken>,
    /// Document origin of the capture the paint worker is painting.
    async_origin: Option<(f64, f64)>,
    /// Root scroll offset the compositor last reported (or the page last
    /// told it). A different DOM offset at publish time is the page's own scroll.
    compositor_offset: Option<(f64, f64)>,
    /// Box kept still when content above it changes size.
    scroll_anchor: Option<crate::script_vm::PageScrollAnchor>,
    /// Anchor box and offset per inner scroller, by scroller layer key.
    inner_scroll_anchors: std::collections::HashMap<u64, (crate::document_runtime::DomHandle, f64)>,
    /// When the compositor last reported a root scroll; anchoring waits while
    /// it is scrolling so the page never moves the offset under it.
    last_compositor_scroll: Option<std::time::Instant>,
    next_scroll_request: u64,
    render_block_since: Option<(RendererDocumentLifecycleIdentity, std::time::Instant)>,
}

impl ViewportFrameState {
    fn pressed_pointer_for(
        &self,
        document: RendererDocumentLifecycleIdentity,
    ) -> Option<RendererViewportPointerInput> {
        self.pressed_pointer.filter(|pointer| {
            pointer.document == document
                && pointer.viewport_revision == self.subscription.viewport_revision
        })
    }

    pub(super) fn discard_document(&mut self) {
        self.painted = None;
        self.editing = Default::default();
        self.pressed_pointer = None;
        self.subscription.updates.send_replace(None);
        self.clear_cursor();
    }

    fn clear_cursor(&mut self) {
        self.sampled_pointer = None;
        self.subscription
            .cursor
            .send_if_modified(|cursor| cursor.take().is_some());
    }

    fn publish_cursor(
        &self,
        document: RendererDocumentLifecycleIdentity,
        kind: RendererViewportCursorKind,
    ) {
        let next = Some(RendererViewportCursor {
            document,
            viewport_revision: self.subscription.viewport_revision,
            kind,
        });
        self.subscription.cursor.send_if_modified(|cursor| {
            let changed = *cursor != next;
            *cursor = next;
            changed
        });
    }
}

impl PageVm {
    /// Synchronizes pointer position within an existing viewport revision.
    /// These updates do not dispatch a DOM mouse event.
    pub(super) fn set_viewport_pointer_position(
        &mut self,
        viewport_revision: u64,
        position: Option<(f64, f64)>,
    ) {
        if self
            .viewport_frames
            .as_ref()
            .is_some_and(|state| state.subscription.viewport_revision == viewport_revision)
        {
            self.update_viewport_pointer_position(position);
        }
    }

    pub(super) fn update_viewport_pointer_position(&mut self, position: Option<(f64, f64)>) {
        let Some(state) = self.viewport_frames.as_mut() else {
            return;
        };
        let position = visible_pointer_position(
            state.subscription.surface,
            self.document_settings.document_activity.visible,
            position,
        );
        if state.pointer != position {
            state.pointer = position;
            if position.is_some() {
                self.wake_viewport_frames();
            } else {
                state.clear_cursor();
                self.vm().clear_viewport_hover();
            }
        }
    }

    fn viewport_pressed_buttons(&self) -> i32 {
        let document = self.document_lifecycle.identity();
        self.viewport_frames
            .as_ref()
            .and_then(|state| state.pressed_pointer_for(document))
            .map_or(0, |pointer| pointer.buttons)
    }

    pub(super) fn dispatch_viewport_pointer(
        &mut self,
        mut input: RendererViewportPointerInput,
    ) -> anyhow::Result<Option<RendererInputDispatchOutcome>> {
        if self.viewport_pressed_buttons() == 0 {
            if input.event == "mouseup" {
                return Ok(None);
            }
            if input.event == "mousemove" {
                input.buttons = 0;
            }
        }
        let outcome = self.dispatch_viewport_mouse(input, (0., 0.))?;
        if outcome.is_some() {
            self.viewport_frames
                .as_mut()
                .expect("input requires a viewport subscription")
                .pressed_pointer = (input.buttons != 0).then_some(input);
        } else if input.event == "mouseup" {
            self.cancel_viewport_pointer(input.document, input.viewport_revision)?;
        }
        Ok(outcome)
    }

    pub(super) fn cancel_viewport_pointer(
        &mut self,
        document: RendererDocumentLifecycleIdentity,
        viewport_revision: u64,
    ) -> anyhow::Result<()> {
        if document == self.document_lifecycle.identity()
            && self
                .viewport_frames
                .as_ref()
                .is_some_and(|state| state.subscription.viewport_revision == viewport_revision)
        {
            self.cancel_active_viewport_pointer()?;
        }
        Ok(())
    }

    fn cancel_active_viewport_pointer(&mut self) -> anyhow::Result<()> {
        let document = self.document_lifecycle.identity();
        let pressed = self.viewport_frames.as_mut().and_then(|state| {
            let pressed = state.pressed_pointer_for(document);
            state.pressed_pointer = None;
            pressed
        });
        if let Some(input) = pressed {
            self.vm_mut()
                .cancel_viewport_mouse(input.position, input.modifiers)?;
            self.wake_viewport_frames();
        }
        Ok(())
    }

    fn accepts_viewport_input(
        &self,
        document: RendererDocumentLifecycleIdentity,
        revision: u64,
    ) -> bool {
        document == self.document_lifecycle.identity()
            && self.document_settings.document_activity.visible
            && self.viewport_frames.as_ref().is_some_and(|state| {
                state.subscription.viewport_revision == revision
                    && state
                        .subscription
                        .updates
                        .borrow()
                        .as_ref()
                        .is_some_and(|frame| frame.document == document && frame.snapshot.is_some())
            })
    }

    fn dispatch_viewport_mouse(
        &mut self,
        input: RendererViewportPointerInput,
        delta: (f64, f64),
    ) -> anyhow::Result<Option<RendererInputDispatchOutcome>> {
        if !self.accepts_viewport_input(input.document, input.viewport_revision) {
            return Ok(None);
        }
        match self.dispatch_mouse_event_at_point_with_pointer(
            input.position.0,
            input.position.1,
            input.event,
            input.button,
            Some(input.buttons),
            input.click_count,
            delta.0,
            delta.1,
            super::RendererPointerEventProperties::default(),
            input.modifiers,
            false,
        ) {
            Ok(outcome) => Ok(Some(outcome)),
            // A document can lose its geometry after the last frame was painted.
            Err(error)
                if error.downcast_ref::<aries_layout::LayoutError>()
                    == Some(&aries_layout::LayoutError::NoLayoutSnapshot) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// A wheel event the compositor already scrolled for: the page sees the
    /// `wheel` event (passive listeners run), but nothing scrolls again.
    pub(super) fn dispatch_compositor_wheel(
        &mut self,
        input: RendererViewportWheelInput,
    ) -> anyhow::Result<()> {
        let _suppressed = crate::script_vm::SuppressWheelDefault::enter();
        self.dispatch_viewport_wheel(input)
    }

    pub(super) fn dispatch_viewport_wheel(
        &mut self,
        input: RendererViewportWheelInput,
    ) -> anyhow::Result<()> {
        use crate::script_vm::WheelDispatchOptions;
        use crate::wheel_input::{WheelInput, WheelPhase, WheelSource};
        if input.document != self.document_lifecycle.identity() {
            return Ok(());
        }
        let phase = match input.phase {
            RendererViewportWheelPhase::Ended => WheelPhase::Ended,
            RendererViewportWheelPhase::Cancelled => WheelPhase::Cancelled,
            RendererViewportWheelPhase::Unspecified => WheelPhase::Unspecified,
            RendererViewportWheelPhase::Started => WheelPhase::Began,
            RendererViewportWheelPhase::Moved => WheelPhase::Changed,
        };
        // Some platforms include the last movement with End. Forward that
        // delta only with current geometry, and always finish the sequence.
        let has_update = match phase {
            WheelPhase::Ended => {
                input.delta != (0., 0.)
                    && self.wheel_position_in_bounds(input.position.0, input.position.1)
            }
            WheelPhase::Cancelled => false,
            _ => true,
        };
        let result =
            if has_update && self.accepts_viewport_input(input.document, input.viewport_revision) {
                let buttons = self.viewport_pressed_buttons();
                let result = self.vm_mut().dispatch_wheel_input(
                    WheelInput {
                        position: input.position,
                        delta: input.delta,
                        modifiers: input.modifiers,
                        timestamp: std::time::Instant::now(),
                        phase: if phase == WheelPhase::Ended {
                            WheelPhase::Changed
                        } else {
                            phase
                        },
                        source: WheelSource::Platform,
                    },
                    WheelDispatchOptions {
                        buttons: Some(buttons),
                        ..Default::default()
                    },
                );
                if result.is_ok() {
                    self.update_viewport_pointer_position(Some(input.position));
                }
                result
            } else {
                Ok(RendererInputDispatchOutcome::default())
            };
        if input.phase.is_terminal() {
            self.vm().wheel_input.borrow_mut().end_platform_sequence();
        }
        if let Err(error) = &result {
            if error.downcast_ref::<aries_layout::LayoutError>()
                == Some(&aries_layout::LayoutError::NoLayoutSnapshot)
            {
                return Ok(());
            }
            tracing::warn!(%error, "viewport wheel dispatch failed");
        }
        result.map(drop)
    }

    pub(super) fn read_viewport_selection(
        &mut self,
        document: RendererDocumentLifecycleIdentity,
    ) -> anyhow::Result<Option<String>> {
        if document != self.document_lifecycle.identity()
            || !self.document_settings.document_activity.focused
        {
            return Ok(None);
        }
        self.vm_mut().viewport_selected_text()
    }

    pub(super) fn drop_viewport_files(
        &mut self,
        document: RendererDocumentLifecycleIdentity,
        x: f64,
        y: f64,
        files: Vec<super::RendererDraggedFile>,
        modifiers: u8,
    ) -> anyhow::Result<bool> {
        if document != self.document_lifecycle.identity()
            || !self.document_settings.document_activity.visible
            || files.is_empty()
        {
            return Ok(false);
        }
        let data = super::RendererDragData {
            items: Vec::new(),
            files,
            directories: Vec::new(),
            drag_operations_mask: 1,
        };
        let entered = self.vm_mut().dispatch_drag_event_at_point(
            x,
            y,
            "dragenter",
            data.clone(),
            modifiers,
        )?;
        if !entered.handled || document != self.document_lifecycle.identity() {
            return Ok(false);
        }
        let outcome = self
            .vm_mut()
            .dispatch_drag_event_at_point(x, y, "drop", data, modifiers)?;
        Ok(outcome.handled)
    }

    pub(super) fn read_viewport_editor(&mut self) -> Option<RendererViewportEditor> {
        if !self.document_settings.document_activity.focused {
            return None;
        }
        let editing = &self.viewport_frames.as_ref()?.editing;
        self.vm.as_mut()?.viewport_editor_snapshot(editing)
    }

    pub(super) fn apply_viewport_edit(
        &mut self,
        edit: RendererViewportEdit,
    ) -> anyhow::Result<RendererViewportEditReply> {
        let last_frame_sequence = self
            .viewport_frames
            .as_ref()
            .map_or(0, |state| state.sequence);
        if edit.document != self.document_lifecycle.identity()
            || !self.document_settings.document_activity.focused
        {
            return Ok(RendererViewportEditReply {
                applied: false,
                editor: None,
                last_frame_sequence,
            });
        }
        let (Some(state), Some(vm)) = (self.viewport_frames.as_mut(), self.vm.as_mut()) else {
            return Ok(RendererViewportEditReply {
                applied: false,
                editor: None,
                last_frame_sequence,
            });
        };
        let applied = vm.apply_viewport_editor_input(&mut state.editing, edit)?;
        self.wake_viewport_frames();
        Ok(RendererViewportEditReply {
            applied,
            editor: self.read_viewport_editor(),
            last_frame_sequence,
        })
    }

    pub(super) fn subscribe_viewport_frames(
        &mut self,
        mut subscription: RendererViewportSubscription,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.layout_configuration.policy.is_realtime(),
            "Viewport frames require the Realtime layout policy"
        );
        if let Err(error) = self.cancel_active_viewport_pointer() {
            tracing::warn!(%error, "could not cancel the previous viewport's pointer input");
        }
        self.set_viewport_surface(Some(subscription.surface))?;
        let pointer = visible_pointer_position(
            subscription.surface,
            self.document_settings.document_activity.visible,
            subscription.initial_pointer_position.take(),
        );
        if pointer.is_none() {
            self.vm().clear_viewport_hover();
        }
        let editing = self
            .viewport_frames
            .as_mut()
            .map(|state| std::mem::take(&mut state.editing))
            .unwrap_or_default();
        self.restore_viewport_frames(Box::new(ViewportFrameState {
            subscription,
            painted: None,
            paint_session: RendererScreencastPaintSession::default(),
            sequence: 0,
            async_token: None,
            async_origin: None,
            compositor_offset: None,
            scroll_anchor: None,
            inner_scroll_anchors: Default::default(),
            last_compositor_scroll: None,
            next_scroll_request: 0,
            render_block_since: None,
            editing,
            pointer,
            sampled_pointer: None,
            pressed_pointer: None,
        }));
        Ok(())
    }

    pub(super) fn restore_viewport_frames(&mut self, state: Box<ViewportFrameState>) {
        self.vm()
            .set_viewport_resource_wake(&state.subscription.resource_wake);
        self.vm().set_viewport_display_clock(Some((
            state.subscription.viewport_revision,
            state.subscription.display_tick_requests.clone(),
        )));
        self.viewport_frames = Some(state);
        self.wake_viewport_frames();
    }

    pub(super) fn take_viewport_frames(&mut self) -> Option<Box<ViewportFrameState>> {
        let frames = self.viewport_frames.take()?;
        if let Some(vm) = &self.vm {
            vm.set_viewport_display_clock(None);
        }
        Some(frames)
    }

    pub(super) fn accept_viewport_display_tick(
        &self,
        revision: u64,
        time: std::time::Instant,
    ) -> bool {
        if let Some(vm) = &self.vm
            && self.document_settings.document_activity.visible
            && self.viewport_frames.as_ref().is_some_and(|state| {
                state.subscription.viewport_revision == revision
                    && !state.subscription.updates.is_closed()
            })
        {
            vm.accept_viewport_display_tick(time)
        } else {
            false
        }
    }

    pub(super) fn wake_viewport_frames(&mut self) {
        if self
            .viewport_frames
            .as_ref()
            .is_some_and(|state| !state.subscription.updates.is_closed())
        {
            self.vm().request_viewport_frame();
        }
    }

    pub(super) fn update_viewport_frame(&mut self) {
        if !self.document_settings.document_activity.visible {
            return;
        }
        let Some(state) = self.viewport_frames.as_ref() else {
            return;
        };
        if state.subscription.updates.is_closed() {
            drop(self.take_viewport_frames());
            self.vm().clear_viewport_hover();
            return;
        }
        // Ladybird-style initial paint gate: suppress the first unstyled frame
        // while render-blocking stylesheets are still loading (up to 3 s max).
        const MAX_RENDER_BLOCK_TIME: std::time::Duration = std::time::Duration::from_secs(3);
        let document = self.document_lifecycle.identity();
        if state.painted.is_none()
            && !self.vm().document_runtime.has_all_blocking_stylesheets_resolved()
        {
            if let Some(state) = self.viewport_frames.as_mut() {
                let (_, started) = *state
                    .render_block_since
                    .filter(|(doc, _)| *doc == document)
                    .get_or_insert((document, std::time::Instant::now()));
                if started.elapsed() < MAX_RENDER_BLOCK_TIME {
                    return;
                }
            }
        }
        let Some(state) = self.viewport_frames.as_ref() else {
            return;
        };
        let surface = state.subscription.surface;
        let viewport = layout_viewport_for_surface(surface);
        let paint_session = state.paint_session.clone();
        let (capture, origin) = if compositor_enabled() {
            let (capture, origin) = self.compositor_capture(surface);
            (capture, Some(origin))
        } else {
            (PaintCaptureRequest::viewport(), None)
        };

        // A frame from the paint worker goes out first.
        match self.vm_mut().poll_async_screen_paint(capture) {
            crate::native_bridge::AsyncScreenPaintPoll::Idle
            | crate::native_bridge::AsyncScreenPaintPoll::Failed => {
                if let Some(state) = self.viewport_frames.as_mut() {
                    state.async_token = None;
                }
            }
            crate::native_bridge::AsyncScreenPaintPoll::InFlight => {
                self.wake_viewport_frames();
                return;
            }
            crate::native_bridge::AsyncScreenPaintPoll::Painted(snapshot) => {
                let (saved, saved_origin) = self
                    .viewport_frames
                    .as_mut()
                    .map(|state| (state.async_token.take(), state.async_origin.take()))
                    .unwrap_or_default();
                if self.document_lifecycle.identity() == document
                    && let Some(saved) = saved
                {
                    self.publish_viewport_frame(
                        document,
                        saved.clone(),
                        saved,
                        Some(snapshot),
                        saved_origin,
                    );
                    return;
                }
            }
        }

        let before = self.vm().visual_state_token(document, viewport, [255; 4]);
        // Borrow the frame state again: the poll above needed `self` mutably.
        let Some(state) = self.viewport_frames.as_ref() else {
            return;
        };
        let pixels_current = state.painted.as_ref() == Some(&before);
        let pointer_to_sample = state
            .pointer
            .filter(|_| !pixels_current || state.pointer != state.sampled_pointer);
        let hover_changed = if let Some(position) = pointer_to_sample {
            let (kind, hover_changed) = self
                .vm()
                .refresh_viewport_pointer(position)
                .unwrap_or_else(|error| {
                    tracing::debug!(%error, "could not resolve viewport cursor");
                    (RendererViewportCursorKind::Default, false)
                });
            let state = self
                .viewport_frames
                .as_mut()
                .expect("viewport subscription");
            // Recheck on the next frame if the hover change moves the hit geometry.
            state.sampled_pointer = (!hover_changed).then_some(position);
            state.publish_cursor(document, kind);
            hover_changed
        } else {
            false
        };
        // A running view transition changes every frame without DOM changes.
        if pixels_current && !hover_changed && !self.vm().view_transition_animating() {
            return;
        }

        let reason = LayoutFlushReason::RenderingOpportunity;
        match self
            .vm()
            .dispatch_async_screen_paint(Some(&paint_session), viewport, capture, reason)
        {
            Ok(crate::native_bridge::AsyncScreenPaint::InFlight) => {
                if let Some(state) = self.viewport_frames.as_mut() {
                    state.async_token = Some(before);
                    state.async_origin = origin;
                }
                self.wake_viewport_frames();
                return;
            }
            Ok(crate::native_bridge::AsyncScreenPaint::NotApplicable) => {}
            Err(error) => {
                tracing::debug!(%error, "paint worker dispatch failed; painting on page thread");
            }
        }

        let vm = self.vm_mut();
        let snapshot = match vm
            .paint_current_screen_layout(Some(&paint_session), viewport, capture, reason)
            .and_then(|snapshot| match snapshot {
                Some(_) => Ok(snapshot),
                None => vm.paint_layout_snapshot_with_capture(
                    viewport,
                    reason,
                    capture,
                    LayoutPublicationRequest::Screen,
                    None,
                ),
            }) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(%error, "could not produce viewport frame");
                return;
            }
        };
        if self.document_lifecycle.identity() != document {
            self.wake_viewport_frames();
            return;
        }
        let after = self.vm().visual_state_token(document, viewport, [255; 4]);
        self.publish_viewport_frame(document, before, after, snapshot, origin);
    }

    /// The root scroll offset (what the wheel default action writes).
    fn root_scroll_offset(&self) -> (f64, f64) {
        let dom = self.vm().document_runtime.dom_host();
        dom.document_element_handle()
            .and_then(|handle| dom.node(handle))
            .and_then(|node| node.as_element())
            .map_or((0.0, 0.0), |element| (element.scroll_left(), element.scroll_top()))
    }

    /// A capture of the viewport plus overscan, in document coordinates, and
    /// the document position of its top-left corner.
    fn compositor_capture(&self, surface: ViewportSurface) -> (PaintCaptureRequest, (f64, f64)) {
        let (scroll_x, scroll_y) = self.root_scroll_offset();
        let width = f64::from(surface.inner_width.max(1));
        let height = f64::from(surface.inner_height.max(1));
        let x = (scroll_x - width * COMPOSITOR_OVERSCAN_X).max(0.0).floor();
        let y = (scroll_y - height * COMPOSITOR_OVERSCAN).max(0.0).floor();
        let right = scroll_x + width * (1.0 + COMPOSITOR_OVERSCAN_X);
        let bottom = scroll_y + height * (1.0 + COMPOSITOR_OVERSCAN);
        let mut capture = PaintCaptureRequest::page_clip(
            aries_layout::LayoutRect::new(
                x as f32,
                y as f32,
                (right - x).ceil() as f32,
                (bottom - y).ceil() as f32,
            ),
            1.0,
        );
        capture.include_viewport_controls = false;
        (capture, (x, y))
    }

    /// Applies a root scroll offset the compositor reported.
    pub(super) fn apply_compositor_scroll(
        &mut self,
        document: RendererDocumentLifecycleIdentity,
        layer: u64,
        offset: (f64, f64),
    ) -> anyhow::Result<()> {
        if document != self.document_lifecycle.identity() || self.vm.is_none() {
            return Ok(());
        }
        if layer != 0 {
            self.vm_mut().apply_compositor_node_scroll(layer, offset.0, offset.1)?;
            return Ok(());
        }
        if let Some(state) = self.viewport_frames.as_mut() {
            state.compositor_offset = Some(offset);
            state.last_compositor_scroll = Some(std::time::Instant::now());
        }
        self.vm_mut().apply_compositor_root_scroll(offset.0, offset.1)?;
        Ok(())
    }

    fn publish_viewport_frame(
        &mut self,
        document: RendererDocumentLifecycleIdentity,
        before: RendererVisualStateToken,
        after: RendererVisualStateToken,
        snapshot: Option<PaintSnapshot>,
        origin: Option<(f64, f64)>,
    ) {
        self.vm().bind_compositor_scroll_slot(document);
        // Scroll anchoring: keep the content the reader looks at still when
        // layout above it changed size. Skipped while the compositor scrolls.
        let mut anchor_hint = None;
        let mut inner_hints = Vec::new();
        if snapshot.is_some() {
            let (mut anchor, scrolling) = self.viewport_frames.as_ref().map_or((None, false), |state| {
                (
                    state.scroll_anchor.clone(),
                    state
                        .last_compositor_scroll
                        .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(150)),
                )
            });
            let _ = self.vm_mut().apply_scroll_anchoring(&mut anchor, scrolling);
            anchor_hint = anchor.as_ref().and_then(|anchor| self.vm().scroll_anchor_hint(anchor));
            let mut inner = self
                .viewport_frames
                .as_mut()
                .map(|state| std::mem::take(&mut state.inner_scroll_anchors))
                .unwrap_or_default();
            inner_hints = self.vm().inner_scroll_anchor_hints(&mut inner);
            if let Some(state) = self.viewport_frames.as_mut() {
                state.scroll_anchor = anchor;
                state.inner_scroll_anchors = inner;
            }
        }
        let editor = self.read_viewport_editor();
        // Root scroll position and range for the window's async scrolling. The
        // offset is the document element's scroll position (what the wheel
        // default action writes); the range comes from the snapshot's overflow
        // extent, so it is an estimate and the window only uses it to clamp.
        let scroll_offset = {
            let dom = self.vm().document_runtime.dom_host();
            dom.document_element_handle()
                .and_then(|handle| dom.node(handle))
                .and_then(|node| node.as_element())
                .map_or((0.0, 0.0), |element| {
                    (element.scroll_left(), element.scroll_top())
                })
        };
        let scroll_range = snapshot.as_ref().map(|snapshot| {
            let mut max = (
                (f64::from(snapshot.content_size.width) - f64::from(snapshot.viewport.css_width))
                    .max(0.0),
                (f64::from(snapshot.content_size.height)
                    - f64::from(snapshot.viewport.css_height))
                .max(0.0),
            );
            // `overflow: hidden` on the viewport (the usual modal or image
            // lightbox scroll lock) leaves the content taller than the
            // viewport, but input must not scroll it: clamp that axis to zero.
            if let Some(root) = &snapshot.root_scroll {
                if !root.allow_x {
                    max.0 = 0.0;
                }
                if !root.allow_y {
                    max.1 = 0.0;
                }
            }
            max
        });
        // The view transition compositor records the live frame as the next
        // old capture and overlays the transition while it animates.
        let snapshot = snapshot.map(|snapshot| {
            self.vm_mut()
                .present_view_transition_frame(Arc::new(snapshot))
        });
        let animating = self.vm().view_transition_animating();
        let compositor = origin.filter(|_| snapshot.is_some()).map(|origin| {
            let editing = editor.is_some();
            let facts = self.vm().compositor_page_facts(scroll_offset, editing);
            let sizes: std::collections::HashMap<u64, (f32, f32)> = snapshot
                .as_deref()
                .map(|snapshot| {
                    snapshot
                        .layers
                        .iter()
                        .map(|layer| (layer.key, (layer.size.width, layer.size.height)))
                        .collect()
                })
                .unwrap_or_default();
            let animations: Arc<[RendererCompositorAnimation]> =
                self.vm_mut().compositor_animations(&sizes).into();
            let state = self
                .viewport_frames
                .as_mut()
                .expect("viewport subscription");
            // A DOM offset the compositor did not report is the page's own
            // scroll: hand it to the compositor once.
            let scroll_request = match state.compositor_offset {
                Some(known) if known == scroll_offset => None,
                _ => {
                    state.compositor_offset = Some(scroll_offset);
                    state.next_scroll_request += 1;
                    Some(RendererCompositorScrollRequest {
                        id: state.next_scroll_request,
                        offset: scroll_offset,
                        smooth: false,
                    })
                }
            };
            RendererCompositorFrame {
                origin,
                blocking_wheel: facts.blocking_wheel,
                blocks_whole_page: facts.blocks_whole_page,
                keyboard_scroll: facts.keyboard_scroll,
                scroll_locked: facts.scroll_locked,
                scroll_request,
                scroll_anchor: anchor_hint,
                inner_scroll_anchors: inner_hints,
                animations,
            }
        });
        let state = self
            .viewport_frames
            .as_mut()
            .expect("viewport subscription");
        state.painted = Some(super::page_screenshot::visual_state_for_rendered_frame(
            before, after,
        ));
        state.sequence += 1;
        state
            .subscription
            .updates
            .send_replace(Some(RendererViewportFrame {
                document,
                viewport_revision: state.subscription.viewport_revision,
                sequence: state.sequence,
                editor,
                snapshot,
                scroll_offset,
                scroll_range,
                compositor,
            }));
        if animating {
            self.wake_viewport_frames();
        }
    }
}

fn visible_pointer_position(
    surface: ViewportSurface,
    visible: bool,
    position: Option<(f64, f64)>,
) -> Option<(f64, f64)> {
    position.filter(|&(x, y)| {
        visible
            && (0.0..f64::from(surface.inner_width)).contains(&x)
            && (0.0..f64::from(surface.inner_height)).contains(&y)
    })
}
