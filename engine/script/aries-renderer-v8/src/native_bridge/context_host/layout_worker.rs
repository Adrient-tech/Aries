//! Page-side half of the layout thread (see `aries_layout::fork`).
//!
//! `aries_layout::fork::LayoutFork` is the mechanism: one `aries-layout`
//! thread that measures (shapes text and solves geometry for) an owned
//! `PreparedLayoutPass`. This file holds the renderer's state for it and
//! describes how a layout overlaps with the page thread.
//!
//! How a layout overlaps with the page
//! -----------------------------------
//! A screen layout has three parts. *Prepare* builds the box tree from the
//! flat DOM tree and computed styles. *Measure* shapes text and solves
//! geometry from that owned tree and the Document's font services. *Finish*
//! projects the result (container-query feedback, inline SVG, embedded frames,
//! paint data, publication) and reads the live DOM again.
//!
//! The ahead path runs prepare and measure on the layout thread:
//!
//! 1. At the end of a page task (`maybe_start_ahead_screen_layout`, called
//!    from the turn-exit style drain), when a rendering opportunity is
//!    scheduled at least a few milliseconds away and the loading coalescer
//!    would not defer it, the first Document that needs a full layout is
//!    chosen: the main Document, else a visible child frame Document in the
//!    viewport its parent placed it in.
//! 2. The page thread records a snapshot of what the box builder reads
//!    (`layout_renderer::box_tree_snapshot`): one walk of the flat tree with
//!    the cascade run for each element. Box construction, style projection,
//!    text collection and the retained-world refresh then run on the layout
//!    thread with the measure step. When the retained world has only a few
//!    changed nodes, the page thread does the scoped refresh itself (it reads
//!    only those nodes) and the thread only measures.
//! 3. The page thread returns to the event loop. Scripts, timers and input
//!    run while the job runs.
//! 4. At the next layout demand (`update_screen_layout`: the rendering
//!    opportunity or a script geometry read) the page thread joins the job. A
//!    geometry read waits for a running job, so it never sees a half-finished
//!    layout, and the result is used only if it is still current. Otherwise
//!    the Document is laid out synchronously as before.
//! 5. Current means: the same Document inputs (DOM, stylesheet, resource and
//!    environment revisions, roots, owners), screen context, viewport, request
//!    and publication epoch, and either no screen style change since the
//!    snapshot, or only CSS animation and transition ticks whose restyle damage
//!    needs no relayout. In that last case the result is published and the
//!    animated styles are projected onto it in the same pass; if projection
//!    fails, the pass runs again synchronously before returning.
//! 6. A snapshot that cannot answer a question the builder asks (a node or
//!    anonymous style it did not record) marks the pass as missed; a missed
//!    pass is discarded. The snapshot never guesses.
//! 7. Wasted work is bounded: each discarded result doubles the number of
//!    task ends that skip starting a new one (capped), and a used result
//!    resets it.
//!
//! The font services of the chosen Document belong to the job while it runs.
//! Every path that reaches font services (`DocumentLayoutState` accessors,
//! font registration and retirement, SVG geometry queries, screen paint,
//! `update_screen_layout`) joins the job first and puts them back.
//!
//! Kill switch: `ARIES_NO_LAYOUT_THREAD=1` disables the layout thread; every
//! layout then runs on the page thread.
//!
//! The layout thread works on a forked copy of the render state, so the page
//! thread keeps running while a pass is measured.

use std::time::{Duration, Instant};

use std::sync::{Arc, Mutex};

use aries_layout::{
    DocumentLayoutServices, LayoutError, LayoutPassRequest, LayoutViewport, MeasuredLayoutPass,
    fork::{ForkPoll, JobInput, LayoutFork, OwnedWebFontDeclaration, layout_thread_enabled},
};

use super::{DocumentLayoutInputs, ScreenLayoutContext};
use crate::{document_runtime::DomHandle, style_engine::ScreenStyleCoverage};

/// A finished result that nobody asked for is dropped after this long, so the
/// measured box tree does not stay resident.
const AHEAD_RESULT_LIFETIME: Duration = Duration::from_millis(500);
/// Largest exponent of the back-off: at most `2^6 - 1` task ends are skipped
/// after repeated stale results.
const MAX_STRIKES: u32 = 6;

/// Whether the layout thread is in use (the kill switch is not set).
///
/// Unit tests keep every layout on the page thread so their pass counts stay
/// deterministic; set `ARIES_AHEAD_LAYOUT_IN_TESTS` to exercise the thread.
pub(super) fn layout_worker_enabled() -> bool {
    if cfg!(test) && std::env::var_os("ARIES_AHEAD_LAYOUT_IN_TESTS").is_none() {
        return false;
    }
    layout_thread_enabled()
}

/// What a job was cut from. Compared with the live values before its result
/// is used.
pub(super) struct AheadJob {
    pub(super) context: ScreenLayoutContext,
    /// The Document laid out (main or a child frame's) and its exact inputs.
    pub(super) input: DocumentLayoutInputs,
    /// The frame viewport the child Document was laid out in (the main
    /// Document uses the context viewport).
    pub(super) viewport: LayoutViewport,
    pub(super) request: LayoutPassRequest,
    pub(super) retain_paint: bool,
    /// `LatestLayoutTreeCache::epoch` after the retained world was taken.
    pub(super) layout_epoch: u64,
    /// `StyleEngine::screen_change_epoch` after the style pass.
    pub(super) style_epoch: u64,
    pub(super) coverage: ScreenStyleCoverage,
    /// Lazy pseudo owners (`::marker`, `::placeholder`) the box builder read on
    /// the layout thread. Merged into `coverage` when the result is used.
    pub(super) lazy_owners: Option<Arc<Mutex<Vec<crate::document_runtime::DomHandle>>>>,
    pub(super) started: Instant,
}

impl AheadJob {
    pub(super) fn document(&self) -> DomHandle {
        self.input.document
    }

    /// The style coverage of the pass, including lazy pseudo owners read on
    /// the layout thread.
    pub(super) fn into_coverage(self) -> ScreenStyleCoverage {
        let mut coverage = self.coverage;
        if let Some(owners) = self.lazy_owners
            && let Ok(owners) = owners.lock()
        {
            coverage.lazy_pseudo_owners.extend(owners.iter().copied());
        }
        coverage
    }
}

/// A job that came back from the layout thread.
pub(super) struct AheadFinished {
    pub(super) job: AheadJob,
    pub(super) measured: Result<MeasuredLayoutPass<DomHandle>, LayoutError>,
}

#[derive(Default)]
enum Slot {
    #[default]
    Idle,
    InFlight(AheadJob),
    Done(AheadFinished),
}

/// What `collect` found.
pub(super) enum Collected {
    /// No job was running.
    Nothing,
    /// The job is still running (non-blocking call only).
    Running,
    /// The job ended. The font services of this Document come back (a fresh
    /// set when the layout thread panicked or died with them).
    Services(DomHandle, Box<DocumentLayoutServices>),
}

/// The layout thread and the state of its single job.
#[derive(Default)]
pub(crate) struct AheadLayoutState {
    fork: LayoutFork<DomHandle>,
    slot: Slot,
    skip: u32,
    strikes: u32,
}

impl AheadLayoutState {
    /// A job runs or a finished result waits to be taken.
    pub(super) fn is_busy(&self) -> bool {
        !matches!(self.slot, Slot::Idle)
    }

    /// Drops a finished result that nobody used within its lifetime.
    pub(super) fn expire_done(&mut self) {
        if let Slot::Done(done) = &self.slot
            && done.job.started.elapsed() > AHEAD_RESULT_LIFETIME
        {
            self.slot = Slot::Idle;
            self.note_stale();
        }
    }

    /// True while the back-off tells the caller to skip this task end.
    pub(super) fn should_skip(&mut self) -> bool {
        if self.skip == 0 {
            return false;
        }
        self.skip -= 1;
        true
    }

    /// A result was discarded, failed or went unused.
    pub(super) fn note_stale(&mut self) {
        self.strikes = (self.strikes + 1).min(MAX_STRIKES);
        self.skip = (1u32 << self.strikes) - 1;
    }

    /// A result was published.
    pub(super) fn note_used(&mut self) {
        self.strikes = 0;
        self.skip = 0;
    }

    /// Starts measuring `prepared` on the layout thread. The services travel
    /// with it. On refusal both come back.
    pub(super) fn dispatch(
        &mut self,
        prepared: impl Into<JobInput<DomHandle>>,
        services: Box<DocumentLayoutServices>,
        declarations: Option<Vec<OwnedWebFontDeclaration>>,
        job: AheadJob,
    ) -> Result<(), Box<DocumentLayoutServices>> {
        if self.is_busy() {
            return Err(services);
        }
        match self.fork.submit(prepared, services, declarations, 0) {
            Ok(()) => {
                self.slot = Slot::InFlight(job);
                Ok(())
            }
            Err(rejected) => Err(rejected.services),
        }
    }

    /// Takes the running job's result. `block` waits for it; otherwise a job
    /// that has not finished reports `Running`.
    pub(super) fn collect(&mut self, block: bool) -> Collected {
        let Slot::InFlight(_) = &self.slot else {
            return Collected::Nothing;
        };
        let output = if block {
            self.fork.wait()
        } else {
            match self.fork.poll() {
                ForkPoll::Running => return Collected::Running,
                ForkPoll::Done(output) => Some(output),
                ForkPoll::Idle => None,
            }
        };
        let Slot::InFlight(job) = std::mem::take(&mut self.slot) else {
            return Collected::Nothing;
        };
        let document = job.document();
        match output {
            Some(output) if !output.panicked => {
                self.slot = Slot::Done(AheadFinished {
                    job,
                    measured: output.measured,
                });
                Collected::Services(document, output.services)
            }
            Some(_) => {
                // Half-updated font services are not trusted. Web fonts are
                // declared again from the stylesheet manifest on the next pass.
                self.note_stale();
                Collected::Services(document, Box::new(DocumentLayoutServices::new()))
            }
            None => {
                // The layout thread died with the job and the services.
                self.note_stale();
                Collected::Services(document, Box::new(DocumentLayoutServices::new()))
            }
        }
    }

    /// Takes the font services of an ended job, waiting for it when `block`.
    /// `None` when no job runs or it has not finished yet.
    pub(crate) fn join(
        &mut self,
        block: bool,
    ) -> Option<(DomHandle, Box<DocumentLayoutServices>)> {
        match self.collect(block) {
            Collected::Services(document, services) => Some((document, services)),
            Collected::Nothing | Collected::Running => None,
        }
    }

    pub(crate) fn is_in_flight(&self) -> bool {
        matches!(self.slot, Slot::InFlight(_))
    }

    /// Drops a finished result without using it.
    pub(in crate::native_bridge::context_host) fn discard_done(&mut self) {
        if matches!(self.slot, Slot::Done(_)) {
            self.slot = Slot::Idle;
            self.note_stale();
        }
    }

    /// The Document a finished result belongs to.
    pub(super) fn done_document(&self) -> Option<DomHandle> {
        match &self.slot {
            Slot::Done(done) => Some(done.job.document()),
            _ => None,
        }
    }

    /// Takes a finished result.
    pub(super) fn take_done(&mut self) -> Option<AheadFinished> {
        match std::mem::take(&mut self.slot) {
            Slot::Done(done) => Some(done),
            other => {
                self.slot = other;
                None
            }
        }
    }
}
