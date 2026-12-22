//! Layout on its own thread (the "fork").
//!
//! Layout has two halves. The first half (`prepare_layout_pass_reusing`) reads
//! the DOM and computed styles and produces an owned `PreparedLayoutPass`: a
//! box tree that holds `Arc` styles and no DOM references. The second half
//! (`measure_prepared_layout_pass`) shapes text with Parley and solves
//! geometry with Taffy. It reads nothing but the prepared pass and the
//! document's `DocumentLayoutServices` (font collection and shaping contexts),
//! and it is where almost all of a layout pass's time goes.
//!
//! The page thread therefore only has to *snapshot* (run the first half),
//! then hand the owned pass and the document's font services to this thread.
//! This is the same split the reference engine makes with its forked render state and
//! stage thread (the reference engine/Rust `render_state`, `stage_thread`, `fork`, BSD-2):
//! take owned inputs at a rendering opportunity, compute on another thread,
//! hand the result back, and let anything that needs the result wait for it.
//!
//! This module is the generic mechanism only. It owns one long-lived
//! `aries-layout` thread and at most one job in flight per `LayoutFork`.
//! The renderer decides when to submit, when to poll, and when a geometry read
//! must `wait` (see `context_host/layout_worker.rs`).
//!
//! A job moves the prepared pass *and* the font services, so while a job runs
//! the page thread has no access to them. The renderer must `wait` before it
//! touches the services (font registration, canvas text, a new pass).
//!
//! Thread safety of what crosses. The font services (`DocumentLayoutServices`:
//! Parley `FontContext` and `LayoutContext`, a per-document Fontique
//! collection with its own fontconfig handle, registered web font bytes in
//! `Arc` blobs) are plain owned data that is `Send` by construction. They
//! travel in `Job` as an ordinary field, so the compiler proves `Send` for
//! them: if a non-`Send` member is ever added (an `Rc`, a raw pointer), the
//! `mpsc` channel below stops compiling. Only the box tree (`Handoff`) needs an
//! `unsafe` claim, and the argument for it is written at `Handoff`. Platform
//! font matching that touches fontconfig from several threads is serialized by
//! `aries_system_fonts`' own lock.
//!
//! Set `ARIES_NO_LAYOUT_THREAD=1` to disable the thread. `layout_thread_enabled`
//! reads the variable once.

use std::{
    fmt::Debug,
    hash::Hash,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{OnceLock, mpsc},
};

use crate::{
    DocumentLayoutServices, LayoutError, MeasuredLayoutPass, PreparedLayoutPass, WebFontDeclaration,
    WebFontFace, measure_prepared_layout_pass,
};

/// `ARIES_NO_LAYOUT_THREAD=1` keeps every layout pass on the page thread.
pub fn layout_thread_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ARIES_NO_LAYOUT_THREAD").is_none())
}

/// Wraps a value that must cross to the layout thread and back.
///
/// SAFETY: a `Handoff` value moves as one owned unit. For a snapshot job the
/// closure owns its snapshot (`ServoArc<ComputedValues>` styles, which parallel
/// styling already shares across threads, owned strings, `Arc` image data and
/// typed metadata) and the retained world; the page thread keeps no handle into
/// any of it and validates the result against live inputs before use; the sender keeps no
/// handle into it while it is away (the renderer waits before it touches the
/// services). Layout styles are held in `Arc`s. The one field Rust cannot prove
/// thread-safe is taffy's `CompactLength`, whose `calc()` form is a raw pointer
/// into immutable, `Arc`-owned computed values that the same styles keep
/// alive; parallel styling already reads those from several threads and
/// nothing writes through the pointer. Per-box `OnceCell` caches live inside
/// the moved boxes and are not shared. This is the same argument as
/// `paint_worker.rs` makes for its `RetainedLayoutWorld`.
///
/// Only the box-tree values are wrapped. The font services, declarations and
/// the epoch are ordinary `Send` data and are checked by the compiler.
struct Handoff<T>(T);
unsafe impl<T> Send for Handoff<T> {}

/// Wraps the whole output (it contains the measured box tree).
struct Crossing<T>(T);
unsafe impl<T> Send for Crossing<T> {}

/// One stylesheet font declaration in owned form. The borrowed
/// `WebFontDeclaration` points into a page-thread snapshot; the layout thread
/// needs its own copy.
#[derive(Clone, Debug)]
pub struct OwnedWebFontDeclaration {
    pub slot: String,
    pub source_key: String,
    pub face: WebFontFace,
}

/// Builds the box tree on the layout thread from an immutable snapshot of
/// what the box builder reads (see the renderer's `layout_snapshot`). It owns
/// everything it reads; nothing in it points into live DOM or style state.
pub type PrepareOnLayoutThread<N> =
    Box<dyn FnOnce() -> Result<PreparedLayoutPass<N>, LayoutError>>;

/// What the job starts from.
pub enum JobInput<N>
where
    N: Copy + Debug + Eq + Hash,
{
    /// The box tree was built on the page thread; only measure here.
    Prepared(PreparedLayoutPass<N>),
    /// Build the box tree here from a snapshot, then measure.
    Snapshot(PrepareOnLayoutThread<N>),
}

impl<N> From<PreparedLayoutPass<N>> for JobInput<N>
where
    N: Copy + Debug + Eq + Hash,
{
    fn from(prepared: PreparedLayoutPass<N>) -> Self {
        Self::Prepared(prepared)
    }
}

struct Job<N>
where
    N: Copy + Debug + Eq + Hash,
{
    prepared: Handoff<JobInput<N>>,
    services: Box<DocumentLayoutServices>,
    /// `Some` when the pass must run inside `with_stylesheet_font_declarations`
    /// (the document has stylesheet web fonts); `None` measures directly.
    declarations: Option<Vec<OwnedWebFontDeclaration>>,
    epoch: u64,
}

/// What the layout thread returns.
pub struct ForkOutput<N>
where
    N: Copy + Debug + Eq + Hash,
{
    /// The measured pass, or why measuring failed (including a panic).
    pub measured: Result<MeasuredLayoutPass<N>, LayoutError>,
    /// The document's font services, always handed back.
    pub services: Box<DocumentLayoutServices>,
    /// The epoch passed to `submit`. The renderer compares it with its current
    /// DOM/style revision and drops the result when it no longer matches.
    pub epoch: u64,
    /// True when the measure call panicked. Measuring changes only shaping
    /// caches and font selection plans, not registered fonts, so the services
    /// are safe to keep; the renderer should still drop the pass's result.
    pub panicked: bool,
}

/// Why `submit` did not start a job. The inputs come back unchanged.
pub struct Rejected<N>
where
    N: Copy + Debug + Eq + Hash,
{
    pub prepared: JobInput<N>,
    pub services: Box<DocumentLayoutServices>,
    pub reason: RejectReason,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RejectReason {
    /// `ARIES_NO_LAYOUT_THREAD` is set.
    Disabled,
    /// A job is already in flight; `wait` for it first.
    Busy,
    /// The thread could not be started or has exited.
    NoThread,
}

/// The state of the single job slot.
pub enum ForkPoll<N>
where
    N: Copy + Debug + Eq + Hash,
{
    /// Nothing submitted and nothing waiting to be taken.
    Idle,
    /// The job is still running.
    Running,
    /// The job finished; the result is yours.
    Done(ForkOutput<N>),
}

/// One layout thread and its single job slot. Owned by the page thread.
pub struct LayoutFork<N>
where
    N: Copy + Debug + Eq + Hash,
{
    sender: Option<mpsc::Sender<Job<N>>>,
    reply: Option<mpsc::Receiver<Crossing<ForkOutput<N>>>>,
    in_flight: bool,
}

impl<N> Default for LayoutFork<N>
where
    N: Copy + Debug + Eq + Hash,
{
    fn default() -> Self {
        Self {
            sender: None,
            reply: None,
            in_flight: false,
        }
    }
}

impl<N> LayoutFork<N>
where
    N: Copy + Debug + Eq + Hash + 'static,
{
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a job has been submitted and its result not yet taken.
    pub fn is_in_flight(&self) -> bool {
        self.in_flight
    }

    /// Starts measuring `prepared` on the layout thread.
    pub fn submit(
        &mut self,
        prepared: impl Into<JobInput<N>>,
        services: Box<DocumentLayoutServices>,
        declarations: Option<Vec<OwnedWebFontDeclaration>>,
        epoch: u64,
    ) -> Result<(), Rejected<N>> {
        let prepared: JobInput<N> = prepared.into();
        let reject = |prepared, services, reason| {
            Err(Rejected {
                prepared,
                services,
                reason,
            })
        };
        if !layout_thread_enabled() {
            return reject(prepared, services, RejectReason::Disabled);
        }
        if self.in_flight {
            return reject(prepared, services, RejectReason::Busy);
        }
        if self.sender.is_none() && !self.spawn() {
            return reject(prepared, services, RejectReason::NoThread);
        }
        let job = Job {
            prepared: Handoff(prepared),
            services,
            declarations,
            epoch,
        };
        let Some(sender) = self.sender.as_ref() else {
            let Job {
                prepared,
                services,
                ..
            } = job;
            return reject(prepared.0, services, RejectReason::NoThread);
        };
        match sender.send(job) {
            Ok(()) => {
                self.in_flight = true;
                Ok(())
            }
            Err(mpsc::SendError(job)) => {
                // The thread exited. Forget it so the next submit starts a new one.
                self.sender = None;
                self.reply = None;
                reject(job.prepared.0, job.services, RejectReason::NoThread)
            }
        }
    }

    /// Takes the finished result without blocking.
    pub fn poll(&mut self) -> ForkPoll<N> {
        if !self.in_flight {
            return ForkPoll::Idle;
        }
        let Some(reply) = &self.reply else {
            self.in_flight = false;
            return ForkPoll::Idle;
        };
        match reply.try_recv() {
            Ok(Crossing(output)) => {
                self.in_flight = false;
                ForkPoll::Done(output)
            }
            Err(mpsc::TryRecvError::Empty) => ForkPoll::Running,
            Err(mpsc::TryRecvError::Disconnected) => {
                // The thread died with the job. The inputs are lost with it.
                self.in_flight = false;
                self.sender = None;
                self.reply = None;
                ForkPoll::Idle
            }
        }
    }

    /// Blocks until the job finishes. `None` when no job is in flight, or when
    /// the thread died and took the job with it (the renderer then lays out
    /// again from scratch on the page thread).
    pub fn wait(&mut self) -> Option<ForkOutput<N>> {
        if !self.in_flight {
            return None;
        }
        let received = self.reply.as_ref()?.recv();
        self.in_flight = false;
        match received {
            Ok(Crossing(output)) => Some(output),
            Err(_) => {
                self.sender = None;
                self.reply = None;
                None
            }
        }
    }

    fn spawn(&mut self) -> bool {
        let (job_sender, job_receiver) = mpsc::channel::<Job<N>>();
        let (reply_sender, reply_receiver) = mpsc::channel::<Crossing<ForkOutput<N>>>();
        let started = std::thread::Builder::new()
            .name("aries-layout".to_owned())
            // Deep documents recurse while building and solving; give the
            // thread the same room as the paint thread.
            .stack_size(32 * 1024 * 1024)
            .spawn(move || {
                while let Ok(job) = job_receiver.recv() {
                    let output = run_job(job);
                    // The page may have gone away; a closed channel is fine.
                    if reply_sender.send(Crossing(output)).is_err() {
                        break;
                    }
                }
            })
            .is_ok();
        if started {
            self.sender = Some(job_sender);
            self.reply = Some(reply_receiver);
        }
        started
    }
}

fn run_job<N>(job: Job<N>) -> ForkOutput<N>
where
    N: Copy + Debug + Eq + Hash,
{
    let Job {
        prepared: Handoff(prepared),
        mut services,
        declarations,
        epoch,
    } = job;
    let result = catch_unwind(AssertUnwindSafe(|| {
        let prepared = match prepared {
            JobInput::Prepared(prepared) => prepared,
            JobInput::Snapshot(build) => build()?,
        };
        match &declarations {
            Some(list) => services.with_stylesheet_font_declarations(
                list.iter().map(|declaration| WebFontDeclaration {
                    slot: &declaration.slot,
                    source_key: &declaration.source_key,
                    face: &declaration.face,
                }),
                |services| measure_prepared_layout_pass(prepared, services),
            ),
            None => measure_prepared_layout_pass(prepared, &mut services),
        }
    }));
    match result {
        Ok(measured) => ForkOutput {
            measured,
            services,
            epoch,
            panicked: false,
        },
        Err(_) => ForkOutput {
            measured: Err(LayoutError::source_contract(
                "layout thread",
                "layout measurement panicked",
            )),
            services,
            epoch,
            panicked: true,
        },
    }
}
