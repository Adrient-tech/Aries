//! The compositor thread: owns the committed layer tree, the scroll offsets,
//! the animations and the tiles, and produces a frame at display rate while
//! anything moves. The page thread never takes part in a frame.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex, RwLock};

use crate::animation::{AnimatedState, AnimationCommand, AnimationEvent, AnimationEventKind, AnimationHost};
use crate::frame::{BuildParams, Dynamic, Frame, Geometry, build_frame};
use crate::geometry::{Point, Size, Transform};
use crate::layer::{LayerId, LayerTree, TreeError};
use crate::raster::{RasterError, TileJob, TileRaster};
use crate::scroll::{Forward, InputEvent, ScrollController, ScrollReport};
use crate::tiles::TileManager;

/// `ARIES_COMPOSITOR=0` returns to the page-thread path.
pub fn enabled() -> bool {
    std::env::var("ARIES_COMPOSITOR").map_or(true, |value| value != "0")
}

#[derive(Clone, Debug)]
pub struct Config {
    pub display_hz: f32,
    pub tile_budget_bytes: usize,
    pub raster_threads: usize,
    /// Scroll speed (CSS px/s) above which low-resolution tiles come first.
    pub fast_scroll_speed: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            display_hz: 60.0,
            tile_budget_bytes: 256 * 1024 * 1024,
            raster_threads: default_raster_threads(),
            fast_scroll_speed: 2400.0,
        }
    }
}

/// Raster workers run one tile each, so the useful count is the machine's own
/// parallelism, less one core for the compositor and the window. A small
/// machine still gets one worker rather than none.
fn default_raster_threads() -> usize {
    if let Some(threads) = std::env::var("ARIES_RASTER_THREADS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|threads| *threads > 0)
    {
        return threads;
    }
    std::thread::available_parallelism()
        .map(|cores| cores.get().saturating_sub(1).clamp(1, 8))
        .unwrap_or(3)
}

/// Everything the compositor tells its host.
#[derive(Debug)]
pub enum CompositorEvent {
    /// A scroller moved: the page applies the offset and fires `scroll`.
    Scroll(ScrollReport),
    Animation(AnimationEvent),
    /// An input event the page still has to see.
    Forward { event: InputEvent, forward: Forward },
    /// The commit with this epoch is now the one being drawn.
    Committed { epoch: u64 },
    CommitRejected { epoch: u64, reason: TreeError },
}

/// The newest frame. The window draws it whenever it paints; a frame is
/// immutable, so the window may keep drawing one while the compositor builds
/// the next (the old frame is also what stays on screen during a resize).
#[derive(Default)]
pub struct FrameMailbox {
    latest: Mutex<Option<Arc<Frame>>>,
}

impl FrameMailbox {
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.latest.lock().clone()
    }

    fn publish(&self, frame: Arc<Frame>) {
        *self.latest.lock() = Some(frame);
    }

    fn clear(&self) {
        *self.latest.lock() = None;
    }
}

enum Command {
    Commit(Box<LayerTree>),
    Input(InputEvent),
    Animation(AnimationCommand),
    Resize { viewport: Size },
    Visible(bool),
    DisplayHz(f32),
    /// The window is about to present: build the next frame now, so frames
    /// follow the display's own cadence instead of a separate timer.
    BeginFrame,
    TileDone(Box<TileJob>, Result<crate::raster::TileBuffer, RasterError>),
    /// Tiles come from another source now (another tab, another renderer).
    SetRaster(Arc<dyn TileRaster>),
    /// Forget the tree and every offset (tab closed or navigation to a new process).
    Reset,
    Shutdown,
}

/// A cheap, cloneable way to talk to the compositor thread from any thread.
#[derive(Clone)]
pub struct CompositorHandle {
    tx: Sender<Command>,
    mailbox: Arc<FrameMailbox>,
}

impl CompositorHandle {
    pub fn commit(&self, tree: LayerTree) {
        let _ = self.tx.send(Command::Commit(Box::new(tree)));
    }

    pub fn input(&self, event: InputEvent) {
        let _ = self.tx.send(Command::Input(event));
    }

    pub fn animation(&self, command: AnimationCommand) {
        let _ = self.tx.send(Command::Animation(command));
    }

    pub fn resize(&self, viewport: Size) {
        let _ = self.tx.send(Command::Resize { viewport });
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.tx.send(Command::Visible(visible));
    }

    /// Called by the window each time it presents. While these keep coming,
    /// the compositor builds one frame per call instead of running its own
    /// 60 Hz timer (two unsynchronised clocks drop and repeat frames, which
    /// shows as judder). If they stop, the timer takes over again.
    pub fn begin_frame(&self) {
        let _ = self.tx.send(Command::BeginFrame);
    }

    pub fn set_display_hz(&self, hz: f32) {
        let _ = self.tx.send(Command::DisplayHz(hz));
    }

    pub fn reset(&self) {
        let _ = self.tx.send(Command::Reset);
    }

    /// Draws tiles through `raster` from now on. Tiles of the old source are dropped.
    pub fn set_raster(&self, raster: Arc<dyn TileRaster>) {
        let _ = self.tx.send(Command::SetRaster(raster));
    }

    pub fn latest_frame(&self) -> Option<Arc<Frame>> {
        self.mailbox.latest()
    }
}

/// Owns the thread. Dropping it stops the thread and its raster workers.
pub struct Compositor {
    handle: CompositorHandle,
    thread: Option<JoinHandle<()>>,
    queue: Arc<JobQueue>,
    workers: Vec<JoinHandle<()>>,
}

impl Compositor {
    /// `wake` runs on the compositor thread after it published a frame or
    /// queued an event; keep it cheap (it should only wake the window).
    pub fn spawn(
        config: Config,
        raster: Arc<dyn TileRaster>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<(Self, Receiver<CompositorEvent>)> {
        let (tx, rx) = mpsc::channel::<Command>();
        let (events_tx, events_rx) = mpsc::channel::<CompositorEvent>();
        let mailbox = Arc::new(FrameMailbox::default());
        let queue = Arc::new(JobQueue::default());
        let arbitrary_scale = raster.arbitrary_scale();
        let raster = Arc::new(RwLock::new(raster));
        let mut workers = Vec::new();
        for index in 0..config.raster_threads.max(1) {
            let queue = queue.clone();
            let raster = raster.clone();
            let results = tx.clone();
            workers.push(
                std::thread::Builder::new()
                    .name(format!("aries-tile-raster-{index}"))
                    .spawn(move || worker(queue, raster, results))?,
            );
        }
        let mut state = State::new(config, mailbox.clone(), queue.clone(), events_tx, wake, arbitrary_scale);
        state.raster = Some(raster);
        let thread = std::thread::Builder::new()
            .name("aries-compositor".into())
            .spawn(move || state.run(rx))?;
        Ok((
            Self { handle: CompositorHandle { tx, mailbox }, thread: Some(thread), queue, workers },
            events_rx,
        ))
    }

    pub fn handle(&self) -> CompositorHandle {
        self.handle.clone()
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        let _ = self.handle.tx.send(Command::Shutdown);
        self.queue.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

// ---- raster workers ----

#[derive(Default)]
struct JobQueue {
    jobs: Mutex<VecDeque<TileJob>>,
    ready: Condvar,
    closed: AtomicBool,
}

impl JobQueue {
    fn push_all(&self, jobs: Vec<TileJob>) {
        if jobs.is_empty() {
            return;
        }
        self.jobs.lock().extend(jobs);
        self.ready.notify_all();
    }

    /// Jobs no worker has started. The compositor re-plans them every frame so
    /// the newest priorities win.
    fn take_unstarted(&self) -> Vec<TileJob> {
        self.jobs.lock().drain(..).collect()
    }

    fn pop(&self) -> Option<TileJob> {
        let mut jobs = self.jobs.lock();
        loop {
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            if let Some(job) = jobs.pop_front() {
                return Some(job);
            }
            self.ready.wait(&mut jobs);
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let _guard = self.jobs.lock();
        self.ready.notify_all();
    }
}

fn worker(queue: Arc<JobQueue>, raster: Arc<RwLock<Arc<dyn TileRaster>>>, results: Sender<Command>) {
    while let Some(job) = queue.pop() {
        let source = raster.read().clone();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| source.raster(&job)))
            .unwrap_or_else(|_| Err(RasterError::Failed("raster panicked".into())));
        if results.send(Command::TileDone(Box::new(job), outcome)).is_err() {
            break;
        }
    }
}

// ---- compositor state ----

struct State {
    config: Config,
    mailbox: Arc<FrameMailbox>,
    queue: Arc<JobQueue>,
    events: Sender<CompositorEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    clock: Instant,
    tree: Option<LayerTree>,
    scroll: ScrollController,
    animations: AnimationHost,
    animated: HashMap<LayerId, AnimatedState>,
    tiles: TileManager,
    geometry: Option<Geometry>,
    viewport: Size,
    visible: bool,
    dirty: bool,
    sequence: u64,
    next_frame: f64,
    /// A window present asked for a frame that has not been built yet.
    begin_pending: bool,
    last_begin: Option<f64>,
    last_frame: f64,
    pending_events: Vec<CompositorEvent>,
    arbitrary_scale: bool,
    raster: Option<Arc<RwLock<Arc<dyn TileRaster>>>>,
}

impl State {
    fn new(
        config: Config,
        mailbox: Arc<FrameMailbox>,
        queue: Arc<JobQueue>,
        events: Sender<CompositorEvent>,
        wake: Arc<dyn Fn() + Send + Sync>,
        arbitrary_scale: bool,
    ) -> Self {
        let budget = config.tile_budget_bytes;
        Self {
            config,
            mailbox,
            queue,
            events,
            wake,
            clock: Instant::now(),
            tree: None,
            scroll: ScrollController::default(),
            animations: AnimationHost::default(),
            animated: HashMap::new(),
            tiles: TileManager::new(budget),
            geometry: None,
            viewport: Size::default(),
            visible: true,
            dirty: false,
            sequence: 0,
            next_frame: 0.0,
            begin_pending: false,
            last_begin: None,
            last_frame: f64::NEG_INFINITY,
            pending_events: Vec::new(),
            arbitrary_scale,
            raster: None,
        }
    }

    fn now(&self) -> f64 {
        self.clock.elapsed().as_secs_f64()
    }

    fn frame_interval(&self) -> f64 {
        1.0 / f64::from(self.config.display_hz.clamp(10.0, 360.0))
    }

    fn run(mut self, rx: Receiver<Command>) {
        loop {
            let now = self.now();
            let received = match self.wait_time(now) {
                Some(wait) => rx.recv_timeout(wait),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match received {
                Ok(command) => {
                    if !self.apply(command) {
                        return;
                    }
                    while let Ok(command) = rx.try_recv() {
                        if !self.apply(command) {
                            return;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.maybe_frame();
        }
    }

    /// How long to sleep. `None` means nothing is going on: block on the channel.
    fn wait_time(&self, now: f64) -> Option<Duration> {
        if !self.visible {
            // Animations still count time and report finishes, slowly.
            return self.animations.is_ticking().then(|| Duration::from_millis(250));
        }
        if self.dirty || self.moving() {
            if self.vsync_driven(now) && !self.begin_pending {
                // Wait for the window; look again after a frame interval in
                // case it stopped painting.
                return Some(Duration::from_secs_f64(self.frame_interval()));
            }
            if self.vsync_driven(now) {
                return Some(Duration::from_secs_f64((self.last_frame + self.frame_interval() * 0.5 - now).max(0.0)));
            }
            return Some(Duration::from_secs_f64((self.next_frame - now).max(0.0)));
        }
        None
    }

    /// The window presented recently, so it paces the frames.
    fn vsync_driven(&self, now: f64) -> bool {
        self.last_begin.is_some_and(|at| now - at < self.frame_interval() * 3.0)
    }

    fn moving(&self) -> bool {
        self.animations.is_ticking()
            || self.scroll.is_active()
            || self.scroll.is_fading(self.now())
            || (self.animations.follows_scroll() && self.dirty)
    }

    fn apply(&mut self, command: Command) -> bool {
        let now = self.now();
        match command {
            Command::Shutdown => return false,
            Command::Commit(tree) => self.commit(*tree, now),
            Command::Input(event) => self.input(event, now),
            Command::Animation(command) => {
                let mut events = Vec::new();
                let layer_exists = |id: LayerId| self.tree.as_ref().is_some_and(|t| t.layer(id).is_some());
                match &command {
                    AnimationCommand::Start(spec) if !layer_exists(spec.layer) => events.push(AnimationEvent {
                        id: spec.id,
                        layer: spec.layer,
                        kind: AnimationEventKind::Canceled,
                        current_time: spec.current_time,
                    }),
                    _ => self.animations.apply(command, now, &mut events),
                }
                self.pending_events.extend(events.into_iter().map(CompositorEvent::Animation));
                self.dirty = true;
            }
            Command::Resize { viewport } => {
                if self.viewport != viewport {
                    self.viewport = viewport;
                    self.dirty = true;
                }
            }
            Command::Visible(visible) => {
                self.visible = visible;
                self.dirty |= visible;
            }
            Command::BeginFrame => {
                self.begin_pending = true;
                self.last_begin = Some(now);
            }
            Command::DisplayHz(hz) => {
                if hz.is_finite() && hz > 0.0 {
                    self.config.display_hz = hz;
                }
            }
            Command::SetRaster(raster) => {
                self.arbitrary_scale = raster.arbitrary_scale();
                if let Some(slot) = &self.raster {
                    *slot.write() = raster;
                }
                // Work queued for the old source is dropped; new tiles come from the new one.
                self.queue.take_unstarted();
                self.tiles = TileManager::new(self.config.tile_budget_bytes);
                if let Some(tree) = &self.tree {
                    self.tiles.sync_tree(tree);
                }
                self.dirty = true;
            }
            Command::TileDone(job, result) => {
                self.tiles.complete(&job, result);
                self.dirty = true;
            }
            Command::Reset => {
                let mut events = Vec::new();
                self.animations.clear(now, &mut events);
                self.pending_events.extend(events.into_iter().map(CompositorEvent::Animation));
                self.tree = None;
                self.scroll.reset();
                self.animated.clear();
                self.geometry = None;
                self.tiles = TileManager::new(self.config.tile_budget_bytes);
                self.mailbox.clear();
            }
        }
        self.flush_events();
        true
    }

    fn commit(&mut self, tree: LayerTree, now: f64) {
        if let Err(reason) = tree.validate() {
            self.pending_events.push(CompositorEvent::CommitRejected { epoch: tree.epoch, reason });
            return;
        }
        if let Some(old) = &self.tree
            && tree.epoch < old.epoch
            && tree.document == old.document
        {
            // A commit that arrives after a newer one (never sent by one renderer, but cheap to refuse).
            return;
        }
        let mut events = Vec::new();
        if self.tree.as_ref().is_some_and(|old| old.document != tree.document) {
            self.animations.clear(now, &mut events);
            self.scroll.reset();
            self.animated.clear();
        } else {
            let alive: std::collections::HashSet<LayerId> = tree.layers.iter().map(|l| l.id).collect();
            self.animations.retain_layers(|id| alive.contains(&id), now, &mut events);
        }
        self.pending_events.extend(events.into_iter().map(CompositorEvent::Animation));
        if self.viewport == Size::default() {
            self.viewport = tree.viewport;
        }
        self.scroll.sync(&tree, now);
        self.tiles.sync_tree(&tree);
        let epoch = tree.epoch;
        self.tree = Some(tree);
        self.geometry = None;
        self.dirty = true;
        self.pending_events.push(CompositorEvent::Committed { epoch });
    }

    fn input(&mut self, event: InputEvent, now: f64) {
        let Some(tree) = &self.tree else {
            // Nothing committed yet: the page has to handle it.
            self.pending_events.push(CompositorEvent::Forward { event, forward: Forward::Full });
            return;
        };
        let geometry = Self::geometry_for(
            &mut self.geometry,
            tree,
            &self.scroll,
            &self.animated,
            &self.animations,
        );
        let outcome = self.scroll.handle(tree, geometry, &event, now);
        if let Some(forward) = outcome.forward {
            self.pending_events.push(CompositorEvent::Forward { event, forward });
        }
        // Offsets changed: placements are stale.
        self.geometry = None;
        self.dirty = true;
    }

    fn geometry_for<'a>(
        slot: &'a mut Option<Geometry>,
        tree: &LayerTree,
        scroll: &ScrollController,
        animated: &HashMap<LayerId, AnimatedState>,
        animations: &AnimationHost,
    ) -> &'a Geometry {
        slot.get_or_insert_with(|| {
            let scroll_of = |id: LayerId| scroll.offset(id);
            let overscroll_of = |id: LayerId| scroll.overscroll(id);
            let max_scale = |id: LayerId| animations.max_scale(id);
            Geometry::compute(
                tree,
                &Dynamic {
                    scroll: &scroll_of,
                    overscroll: &overscroll_of,
                    animated,
                    animation_max_scale: &max_scale,
                },
            )
        })
    }

    fn maybe_frame(&mut self) {
        let now = self.now();
        if !self.visible {
            // Keep animation state and events moving without drawing.
            if self.animations.is_ticking() {
                let mut events = Vec::new();
                self.animations.tick(now, &mut self.animated, &mut events);
                self.pending_events.extend(events.into_iter().map(CompositorEvent::Animation));
                self.flush_events();
            }
            return;
        }
        if !(self.dirty || self.moving()) {
            return;
        }
        let interval = self.frame_interval();
        if self.vsync_driven(now) {
            // One frame per present; never two inside half an interval.
            if !self.begin_pending || now - self.last_frame < interval * 0.5 {
                return;
            }
        } else if now < self.next_frame {
            return;
        }
        self.begin_pending = false;
        self.last_frame = now;
        self.next_frame = if now - self.next_frame > interval * 2.0 { now + interval } else { self.next_frame + interval };
        self.dirty = false;
        self.frame(now);
    }

    fn frame(&mut self, now: f64) {
        if self.tree.is_none() {
            return;
        }
        self.scroll.tick(now);
        let mut events = Vec::new();
        let scroll_ref = &self.scroll;
        let offset_of = |id: LayerId| scroll_ref.offset(id);
        let tree_ref = &self.tree;
        let base_of = |id: LayerId| {
            tree_ref
                .as_ref()
                .and_then(|tree| tree.layers.iter().find(|layer| layer.id == id))
                .map_or((Transform::IDENTITY, 1.0), |layer| (layer.transform, layer.opacity))
        };
        self.animations.tick_with_base(now, &offset_of, &base_of, &mut self.animated, &mut events);
        self.pending_events.extend(events.into_iter().map(CompositorEvent::Animation));
        self.geometry = None;
        for report in self.scroll.take_reports() {
            self.pending_events.push(CompositorEvent::Scroll(report));
        }
        // Unstarted raster work is planned again with this frame's priorities.
        for job in self.queue.take_unstarted() {
            self.tiles.unqueue(&job);
        }
        let Some(tree) = &self.tree else { return };
        let geometry = Self::geometry_for(&mut self.geometry, tree, &self.scroll, &self.animated, &self.animations);
        self.sequence += 1;
        let scroll_ref = &self.scroll;
        let scroll_of = |id: LayerId| scroll_ref.offset(id);
        let velocity_of = |id: LayerId| scroll_ref.velocity(id);
        let alpha_of = |id: LayerId| scroll_ref.scrollbar_alpha(id, now);
        let viewport = if self.viewport == Size::default() { tree.viewport } else { self.viewport };
        let frame = build_frame(
            tree,
            geometry,
            &scroll_of,
            &mut self.tiles,
            &BuildParams {
                sequence: self.sequence,
                viewport,
                scroll_velocity: &velocity_of,
                fast_scroll_speed: self.config.fast_scroll_speed,
                arbitrary_scale: self.arbitrary_scale,
                scrollbar_alpha: &alpha_of,
            },
        );
        // Keep every raster worker fed for one frame: eight tiles per worker,
        // never fewer than the old 32, capped so a large window still yields
        // at frame rate.
        let per_frame_tiles = (self.config.raster_threads * 8).clamp(32, 128);
        let jobs = self.tiles.end_frame(tree.document, per_frame_tiles);
        self.queue.push_all(jobs);
        self.mailbox.publish(Arc::new(frame));
        self.flush_events();
        (self.wake)();
    }

    fn flush_events(&mut self) {
        if self.pending_events.is_empty() {
            return;
        }
        for event in self.pending_events.drain(..) {
            if self.events.send(event).is_err() {
                break;
            }
        }
        (self.wake)();
    }
}

#[allow(dead_code)]
fn _point_used(p: Point) -> Point {
    p
}

#[cfg(test)]
mod raster_thread_tests {
    use super::{default_raster_threads, Config};

    #[test]
    fn raster_workers_follow_the_machine_and_stay_bounded() {
        let workers = default_raster_threads();
        assert!((1..=8).contains(&workers), "{workers}");
        let cores = std::thread::available_parallelism().map(|cores| cores.get());
        if let Ok(cores) = cores {
            if cores > 1 && std::env::var_os("ARIES_RASTER_THREADS").is_none() {
                assert_eq!(workers, (cores - 1).clamp(1, 8), "cores={cores}");
            }
        }
    }

    #[test]
    fn the_default_config_uses_the_machine_count() {
        assert_eq!(Config::default().raster_threads, default_raster_threads());
    }
}
