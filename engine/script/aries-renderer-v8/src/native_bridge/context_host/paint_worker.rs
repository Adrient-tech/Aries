//! Screen paint for animation-only frames, off the page thread.
//!
//! An animation frame (CSS animation or transition changing transform,
//! opacity, colour) does not change layout. It needs two jobs: re-project the
//! retained layout world with the new styles (`project_screen_styles`), then
//! capture a `PaintSnapshot` from it. Both used to run on the page thread and
//! cost most of its frame time. This module moves them to one long-lived
//! `aries-paint` thread, the same split the reference engine uses for its paint thread.
//!
//! How a frame flows:
//! 1. The layout phase finds that the styles can be projected. Instead of
//!    projecting, `stash_projection` keeps the new styles (`pending`).
//! 2. The viewport code calls `dispatch_async_screen_paint`. The page thread
//!    resolves everything the worker could not read without the DOM (CSS image
//!    states, live image/canvas/video frames, scroll offsets), moves the
//!    `RetainedLayoutWorld` into a job, clones the published tree, and returns.
//! 3. The worker projects, paints and sends the new tree, the world and the
//!    snapshot back.
//! 4. `poll_async_screen_paint` installs the result and hands out the snapshot.
//!
//! While a job runs it owns the world. The page thread keeps the old tree for
//! geometry reads. Anything that needs the world (a full layout, an SVG
//! refresh, the next projection) first calls `settle_paint_worker`, which waits
//! for the job and installs its result. A pending projection that was never
//! dispatched is projected on the page thread instead, so geometry reads never
//! see stale boxes.
//!
//! If the worker cannot finish (projection bails, an inline SVG needs the
//! DOM, a CSS image is unknown), the result says so. The page thread then
//! falls back to the ordinary synchronous path, or drops the world so the next
//! frame lays out from scratch. Nothing is painted from guessed data.
#![cfg(feature = "devtools")]

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::{Arc, OnceLock, mpsc},
};

use aries_layout::{
    FrozenLayoutTree, LayoutCssImageState, LayoutError, LayoutFlushReason, LayoutImageResource,
    LayoutPoint, LayoutPseudo, LayoutViewport, PaintCaptureRequest, PaintSnapshot,
    RetainedLayoutWorld,
};
use style::{properties::ComputedValues, servo_arc::Arc as StyleArc};

use super::{PageScriptHost, screencast_paint::RendererScreencastPaintSession};
use crate::{document_runtime::DomHandle, layout_renderer::SvgGeometry};

type Styles = Vec<(DomHandle, StyleArc<ComputedValues>)>;
type PseudoStyles = Vec<(DomHandle, LayoutPseudo, StyleArc<ComputedValues>)>;

/// `ARIES_NO_PAINT_THREAD=1` keeps every frame on the page thread.
pub(super) fn paint_worker_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ARIES_NO_PAINT_THREAD").is_none())
}

/// What `dispatch_async_screen_paint` did.
#[derive(Debug)]
pub(crate) enum AsyncScreenPaint {
    /// Nothing was started. The caller paints through the synchronous path.
    NotApplicable,
    /// A job runs now (or was already running). Poll for its snapshot.
    InFlight,
}

/// What `poll_async_screen_paint` found.
pub(crate) enum AsyncScreenPaintPoll {
    /// No job and no finished snapshot.
    Idle,
    /// The job has not finished yet.
    InFlight,
    /// The finished frame, ready to publish.
    Painted(PaintSnapshot),
    /// The job could not paint, or its result went stale. Paint synchronously.
    Failed,
}

/// Styles that animation changed since the last projection.
pub(super) struct PendingProjection {
    styles: Styles,
    pseudo_styles: PseudoStyles,
    /// False when the changes only repaint (no coordinate or overflow work).
    project: bool,
}

#[derive(Default)]
pub(super) struct PaintWorkerState {
    sender: Option<mpsc::Sender<PaintJob>>,
    pending: Option<PendingProjection>,
    slot: Slot,
}

#[derive(Default)]
enum Slot {
    #[default]
    Idle,
    InFlight(InFlight),
    Done(Done),
}

struct InFlight {
    reply: mpsc::Receiver<JobResult>,
    /// Layout publication this job was cut from. A later publication, retire
    /// or paint discard makes the result unusable.
    epoch: u64,
    /// Visual state at dispatch. A later visual change makes the snapshot stale.
    generation: u64,
}

struct Done {
    finished: Finished,
    epoch: u64,
    generation: u64,
}

enum Finished {
    Painted(PaintSnapshot),
    Failed,
}

impl PaintWorkerState {
    pub(super) fn is_active(&self) -> bool {
        self.pending.is_some() || matches!(self.slot, Slot::InFlight(_))
    }

    pub(super) fn is_in_flight(&self) -> bool {
        matches!(self.slot, Slot::InFlight(_))
    }

    /// Keeps the styles of this frame. A snapshot that finished earlier no
    /// longer matches them.
    pub(super) fn stash_projection(
        &mut self,
        styles: Styles,
        pseudo_styles: PseudoStyles,
        project: bool,
    ) {
        if matches!(self.slot, Slot::Done(_)) {
            self.slot = Slot::Idle;
        }
        match &mut self.pending {
            Some(pending) => {
                // Later styles replace earlier ones for the same node.
                pending.styles.extend(styles);
                pending.pseudo_styles.extend(pseudo_styles);
                pending.project |= project;
            }
            None => {
                self.pending = Some(PendingProjection {
                    styles,
                    pseudo_styles,
                    project,
                });
            }
        }
    }

    /// Forgets a finished snapshot (a synchronous paint replaces it).
    pub(super) fn discard_done(&mut self) {
        if matches!(self.slot, Slot::Done(_)) {
            self.slot = Slot::Idle;
        }
    }

    fn sender(&mut self) -> Option<&mpsc::Sender<PaintJob>> {
        if self.sender.is_none() {
            let (sender, receiver) = mpsc::channel::<PaintJob>();
            spawn_paint_thread(receiver)?;
            self.sender = Some(sender);
        }
        self.sender.as_ref()
    }
}

/// Starts the long-lived worker. It exits when the page drops its sender.
fn spawn_paint_thread(receiver: mpsc::Receiver<PaintJob>) -> Option<()> {
    std::thread::Builder::new()
        .name("aries-paint".to_owned())
        // Large pages recurse deeply while painting; give the worker room.
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            while let Ok(job) = receiver.recv() {
                let reply = job.reply.clone();
                let result = run_job(job);
                // The page may have gone away; a closed channel is fine.
                let _ = reply.send(result);
            }
        })
        .ok()
        .map(drop)
}

/// Everything the worker needs, owned, so it never touches the DOM.
struct PaintJob {
    work: Box<RetainedLayoutWorld<DomHandle>>,
    /// Shared with the published layout; the worker only reads it.
    old_tree: Arc<FrozenLayoutTree<DomHandle>>,
    pending: PendingProjection,
    scroll_offsets: HashMap<DomHandle, LayoutPoint>,
    capture: PaintCaptureRequest,
    css_images: HashMap<String, LayoutCssImageState>,
    live_replaced: HashMap<DomHandle, LayoutImageResource>,
    reply: mpsc::Sender<JobResult>,
}

struct JobResult {
    work: Box<RetainedLayoutWorld<DomHandle>>,
    /// The projected tree. `None` when only repaint styles changed.
    tree: Option<FrozenLayoutTree<DomHandle>>,
    /// False when the styles could not be applied to the world.
    projected: bool,
    paint: Option<PaintOutput>,
}

struct PaintOutput {
    snapshot: PaintSnapshot,
    svg_geometry: SvgGeometry,
}

// SAFETY: the job crosses to the worker and back as one owned value; the page
// thread keeps no handle into `work` while it is away (it waits in
// `settle_paint_worker` before touching the world). Layout styles are held in
// `Arc`s. The one field Rust cannot see as thread-safe is taffy's
// `CompactLength`, whose `calc()` form is a raw pointer to an
// `aries_style::CalcLengthPercentage` inside immutable, `Arc`-owned computed
// values that the same styles keep alive. Those values are already read from
// several threads by parallel styling, and nothing writes through the pointer.
unsafe impl Send for PaintJob {}
unsafe impl Send for JobResult {}

fn run_job(job: PaintJob) -> JobResult {
    let PaintJob {
        mut work,
        old_tree,
        pending,
        scroll_offsets,
        capture,
        css_images,
        live_replaced,
        reply: _,
    } = job;
    let mut tree = None;
    let projected = if pending.project {
        let missed = Cell::new(false);
        let projected = work.project_screen_styles(
            &old_tree,
            pending.styles,
            pending.pseudo_styles,
            |source| {
                scroll_offsets.get(&source).copied().unwrap_or_else(|| {
                    // A scroll container the page thread did not sample.
                    missed.set(true);
                    LayoutPoint::ZERO
                })
            },
        );
        match projected {
            Some(next) if !missed.get() => {
                tree = Some(next);
                true
            }
            _ => false,
        }
    } else {
        work.update_repaint_styles(pending.styles)
    };
    if !projected {
        return JobResult {
            work,
            tree: None,
            projected: false,
            paint: None,
        };
    }
    let painted_tree = tree.as_ref().unwrap_or(&*old_tree);
    let paint = paint_without_dom(&work, painted_tree, capture, &css_images, &live_replaced);
    JobResult {
        work,
        tree,
        projected: true,
        paint,
    }
}

/// The same paint as `paint_retained_document`, with owned inputs. Returns
/// `None` when the result would differ from the page-thread paint (an inline
/// SVG needs solving, a CSS image URL was never sampled).
fn paint_without_dom(
    work: &RetainedLayoutWorld<DomHandle>,
    tree: &FrozenLayoutTree<DomHandle>,
    capture: PaintCaptureRequest,
    css_images: &HashMap<String, LayoutCssImageState>,
    live_replaced: &HashMap<DomHandle, LayoutImageResource>,
) -> Option<PaintOutput> {
    let _paint_span = aries_trace::timeline::span("devtools.timeline", "Paint");
    let needs_page_thread = Cell::new(false);
    let css_image = |_root: DomHandle, url: &str| {
        css_images.get(url).cloned().unwrap_or_else(|| {
            needs_page_thread.set(true);
            LayoutCssImageState::default()
        })
    };
    let replaced_image =
        |source: DomHandle, _kind: aries_layout::LayoutReplacedKind| live_replaced.get(&source).cloned();
    // `detached_paint_ready` ran before dispatch, so every inline SVG already
    // has its solved layout. Solving needs the DOM; refuse instead.
    let solve_svg = |_root: DomHandle,
                     _viewport: LayoutViewport,
                     _node: DomHandle,
                     _style: &aries_layout::ResolvedLayoutStyle,
                     _size: aries_layout::LayoutSize,
                     _options: aries_layout::InlineSvgSolveOptions<'_, DomHandle>|
     -> Option<std::sync::Arc<aries_layout::SvgLayoutResult<DomHandle>>> {
        needs_page_thread.set(true);
        None
    };
    let geometry = RefCell::new(SvgGeometry::new());
    let inline_svg =
        |node: DomHandle,
         input: &std::sync::Arc<aries_layout::SvgLayoutResult<DomHandle>>,
         size: aries_layout::LayoutSize| {
            let collect_geometry = tree.pending_svg_viewport(node).is_some();
            let (image, objects) =
                crate::layout_renderer::project_svg_paint(input, size, collect_geometry)
                    .map_or_else(
                        || (None, Vec::new()),
                        |(image, objects)| (Some(image), objects),
                    );
            if collect_geometry {
                geometry.borrow_mut().push(aries_layout::SvgLayoutUpdate {
                    root: node,
                    objects,
                    result: Some(input.clone()),
                });
            }
            image
        };
    let snapshot = work
        .paint(
            tree,
            capture,
            None,
            &css_image,
            &replaced_image,
            &solve_svg,
            &inline_svg,
            // Embedded frames never reach the worker (dispatch checks).
            &mut |_, _, _| Ok(None),
        )
        .ok()?;
    (!needs_page_thread.get()).then(|| PaintOutput {
        snapshot,
        svg_geometry: geometry.into_inner(),
    })
}

impl PageScriptHost {
    /// Waits for a running paint job, then projects any pending styles on this
    /// thread. Call before anything reads the retained world or its geometry.
    pub(super) fn settle_paint_worker(&self) {
        if !self.document_layout_state.borrow().paint_worker.is_active() {
            return;
        }
        self.join_paint_job();
        self.flush_pending_projection();
    }

    /// Blocks until the running job (if any) finished, and installs it.
    fn join_paint_job(&self) {
        let job = {
            let mut layout = self.document_layout_state.borrow_mut();
            match std::mem::take(&mut layout.paint_worker.slot) {
                Slot::InFlight(job) => Some(job),
                other => {
                    layout.paint_worker.slot = other;
                    None
                }
            }
        };
        if let Some(job) = job {
            // `Err` means the worker thread died; the world is lost.
            let result = job.reply.recv().ok();
            self.install_paint_result(job.epoch, job.generation, result);
        }
    }

    /// Projects styles that were stashed but never handed to the worker.
    fn flush_pending_projection(&self) {
        let pending = self
            .document_layout_state
            .borrow_mut()
            .paint_worker
            .pending
            .take();
        let Some(pending) = pending else {
            return;
        };
        let applied = {
            let mut layout = self.document_layout_state.borrow_mut();
            if pending.project {
                layout.update_screen_style_projection(
                    pending.styles,
                    pending.pseudo_styles,
                    |source| crate::layout_renderer::native_scroll_offset(self.dom_host(), source),
                )
            } else {
                layout.update_repaint_styles(pending.styles)
            }
        };
        if applied {
            if pending.project {
                self.clear_layout_rect_cache();
            }
        } else {
            self.abandon_main_layout_work();
        }
    }

    /// Drops the retained world and the revision stamp, so the next screen
    /// update lays out from the DOM instead of reusing a half-updated world.
    fn abandon_main_layout_work(&self) {
        {
            let mut layout = self.document_layout_state.borrow_mut();
            if let Some(member) = layout.latest_layout.main_mut() {
                member.work = None;
                member.revisions = None;
            }
        }
        self.dom_host().track_layout_changes(None);
        self.clear_layout_rect_cache();
    }

    fn install_paint_result(&self, epoch: u64, generation: u64, result: Option<JobResult>) {
        let mut abandon = false;
        let finished = {
            let mut layout = self.document_layout_state.borrow_mut();
            'install: {
                if layout.latest_layout.epoch() != epoch {
                    // The publication changed while the job ran. Its world and
                    // snapshot belong to an older layout.
                    break 'install Finished::Failed;
                }
                let Some(result) = result else {
                    abandon = true;
                    break 'install Finished::Failed;
                };
                if !result.projected {
                    abandon = true;
                    break 'install Finished::Failed;
                }
                let Some(member) = layout.latest_layout.main_mut() else {
                    break 'install Finished::Failed;
                };
                let root = member.tree.source_root();
                member.work = Some(result.work);
                if let Some(tree) = result.tree {
                    layout.latest_layout.replace_projection(tree);
                }
                let Some(paint) = result.paint else {
                    break 'install Finished::Failed;
                };
                if !paint.svg_geometry.is_empty()
                    && let Some(document) = self.layout_document_for_source(root)
                    && layout
                        .append_svg_geometry(document, root, paint.svg_geometry)
                        .is_err()
                {
                    break 'install Finished::Failed;
                }
                Finished::Painted(paint.snapshot)
            }
        };
        if abandon {
            self.abandon_main_layout_work();
        }
        self.document_layout_state.borrow_mut().paint_worker.slot = Slot::Done(Done {
            finished,
            epoch,
            generation,
        });
    }

    /// Starts projection + paint of the pending animation styles on the paint
    /// worker. Only the live viewport (`session` is `Some`) and only a single
    /// Document without embedded frames qualify; everything else returns
    /// `NotApplicable` and the caller paints synchronously.
    pub(crate) fn dispatch_async_screen_paint(
        &self,
        session: Option<&RendererScreencastPaintSession>,
        viewport: LayoutViewport,
        capture: PaintCaptureRequest,
        _reason: LayoutFlushReason,
    ) -> Result<AsyncScreenPaint, LayoutError> {
        let (Some(state), Some(session)) = (&self.realtime_layout_state, session) else {
            return Ok(AsyncScreenPaint::NotApplicable);
        };
        let document = self.document_handle();
        if !paint_worker_enabled() || viewport != self.layout_viewport_for_document(document) {
            return Ok(AsyncScreenPaint::NotApplicable);
        }
        {
            let layout = self.document_layout_state.borrow();
            if layout.paint_worker.is_in_flight() {
                return Ok(AsyncScreenPaint::InFlight);
            }
            if layout.paint_worker.pending.is_none() {
                return Ok(AsyncScreenPaint::NotApplicable);
            }
        }
        state
            .screen_paint_consumers
            .attach(session, &self.document_layout_state);

        // Read what can be checked without moving anything.
        let (tree, scroll_sources, live_sources, epoch, generation) = {
            let layout = self.document_layout_state.borrow();
            let Some(member) = layout.latest_layout.main() else {
                return Ok(AsyncScreenPaint::NotApplicable);
            };
            let Some(work) = member.work.as_deref() else {
                return Ok(AsyncScreenPaint::NotApplicable);
            };
            if !work.has_full_paint()
                || member.tree.embedded_frames().next().is_some()
                || !work.detached_paint_ready(&member.tree)
            {
                return Ok(AsyncScreenPaint::NotApplicable);
            }
            (
                Arc::clone(&member.tree),
                member.tree.scroll_offset_sources(),
                work.live_replaced_sources(),
                layout.latest_layout.epoch(),
                layout.visual_state_generation(),
            )
        };

        // Resolve the DOM-bound paint inputs on this thread.
        let scroll_offsets = scroll_sources
            .into_iter()
            .map(|source| {
                (
                    source,
                    crate::layout_renderer::native_scroll_offset(self.dom_host(), source),
                )
            })
            .collect();
        let images = self.css_image_paint_snapshot();
        let mut css_images = HashMap::new();
        for reference in state.css_images.borrow().iter() {
            let Some(owner) = self.layout_document_for_source(reference.source) else {
                continue;
            };
            css_images
                .entry(reference.resolved_url.clone())
                .or_insert_with(|| images.image(owner, &reference.resolved_url));
        }
        let mut live_replaced = HashMap::new();
        for (source, kind) in live_sources {
            if let Some(image) = crate::layout_renderer::native_replaced_image(self, source, kind)
            {
                live_replaced.insert(source, image);
            }
        }

        // Hand the world to the worker.
        let mut layout = self.document_layout_state.borrow_mut();
        let Some(pending) = layout.paint_worker.pending.take() else {
            return Ok(AsyncScreenPaint::NotApplicable);
        };
        let Some(work) = layout
            .latest_layout
            .main_mut()
            .and_then(|member| member.work.take())
        else {
            layout.paint_worker.pending = Some(pending);
            return Ok(AsyncScreenPaint::NotApplicable);
        };
        let (reply, receiver) = mpsc::channel();
        let job = PaintJob {
            work,
            old_tree: tree,
            pending,
            scroll_offsets,
            capture,
            css_images,
            live_replaced,
            reply,
        };
        let sent = match layout.paint_worker.sender() {
            Some(sender) => sender.send(job).map_err(|error| error.0),
            None => Err(job),
        };
        match sent {
            Ok(()) => {
                layout.paint_worker.slot = Slot::InFlight(InFlight {
                    reply: receiver,
                    epoch,
                    generation,
                });
                Ok(AsyncScreenPaint::InFlight)
            }
            Err(job) => {
                // No worker thread. Put everything back for the sync path.
                layout.paint_worker.sender = None;
                layout.paint_worker.pending = Some(job.pending);
                if let Some(member) = layout.latest_layout.main_mut() {
                    member.work = Some(job.work);
                }
                Ok(AsyncScreenPaint::NotApplicable)
            }
        }
    }

    /// Non-blocking. Installs a finished job and returns its snapshot.
    pub(crate) fn poll_async_screen_paint(&self) -> AsyncScreenPaintPoll {
        let finished_now = {
            let layout = self.document_layout_state.borrow();
            match &layout.paint_worker.slot {
                Slot::Idle => return AsyncScreenPaintPoll::Idle,
                Slot::InFlight(job) => match job.reply.try_recv() {
                    Ok(result) => Some((job.epoch, job.generation, Some(result))),
                    Err(mpsc::TryRecvError::Empty) => return AsyncScreenPaintPoll::InFlight,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Some((job.epoch, job.generation, None))
                    }
                },
                Slot::Done(_) => None,
            }
        };
        if let Some((epoch, generation, result)) = finished_now {
            self.install_paint_result(epoch, generation, result);
        }
        let mut layout = self.document_layout_state.borrow_mut();
        let Slot::Done(done) = std::mem::take(&mut layout.paint_worker.slot) else {
            return AsyncScreenPaintPoll::Idle;
        };
        let fresh = done.epoch == layout.latest_layout.epoch()
            && done.generation == layout.visual_state_generation();
        match done.finished {
            Finished::Painted(snapshot) if fresh => AsyncScreenPaintPoll::Painted(snapshot),
            _ => AsyncScreenPaintPoll::Failed,
        }
    }
}
