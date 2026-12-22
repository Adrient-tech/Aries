use std::{ops::Range, sync::Arc};

use anyhow::{Context as _, Result};
use aries_page_types::ViewportSurface;
use aries_gpu_layer::GpuPageImage;
use aries_layout::PaintSnapshot;
use aries_paint::{
    RasterBufferLayout, RasterPixelFormat, raster_buffer_layout, raster_damage_ranges,
    raster_snapshot_ranges_into, raster_snapshot_to_gpu,
};
use aries_renderer_v8::{
    PageId, RendererDocumentToken, RendererFrameToken, RendererLifecycleEpoch,
    RendererDocumentLifecycleIdentity, RendererRasterStream, RendererViewportCursor,
    RendererViewportEditor, RendererViewportFrame,
};
use parking_lot::Mutex;
use tokio::{sync::watch, task::JoinHandle};

use super::gpu_layers::{self, GpuLayer, OverlayRaster, OverlaySegment};
use super::{Page, ViewportFrames};

/// Device-pixel height of an independently updated viewport band.
pub const VIEWPORT_BAND_HEIGHT: u32 = 256;

/// Pixel memory that lives outside the heap, for example a shared-memory
/// region of a renderer process. `id` names the region to the other process.
pub trait ExternalPixelStorage: Send + Sync {
    fn id(&self) -> u64;
    fn bytes(&self) -> &[u8];
    /// Writable view; `None` for read-only storage (frames lent by another process).
    fn bytes_mut(&mut self) -> Option<&mut [u8]>;
}

/// Where the pixels of one slot live.
enum PixelStorage {
    Heap(Vec<u8>),
    External(Box<dyn ExternalPixelStorage>),
}

impl PixelStorage {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Heap(bytes) => bytes,
            Self::External(storage) => storage.bytes(),
        }
    }

    /// Exactly `len` writable bytes.
    fn writable(&mut self, len: usize) -> Result<&mut [u8]> {
        match self {
            Self::Heap(bytes) => {
                bytes.resize(len, 0);
                Ok(bytes.as_mut_slice())
            }
            Self::External(storage) => {
                let bytes = storage.bytes_mut().context("viewport storage is read-only")?;
                anyhow::ensure!(bytes.len() >= len, "viewport storage is too small");
                Ok(&mut bytes[..len])
            }
        }
    }

    fn external_id(&self) -> Option<u64> {
        match self {
            Self::Heap(_) => None,
            Self::External(storage) => Some(storage.id()),
        }
    }
}

struct ViewportSlot {
    bytes: Arc<PixelStorage>,
    versions: Option<Arc<[u64]>>,
}

#[derive(Clone)]
struct ViewportPixels {
    bytes: Arc<PixelStorage>,
    band_versions: Arc<[u64]>,
}

/// Keeps the pixels of a published frame from being repainted while another
/// process still shows them. Drop it when that process is done.
pub struct ViewportFrameLease {
    _bytes: Arc<PixelStorage>,
}

/// What one frame carries besides CPU pixels: GPU canvases drawn over the page,
/// segments of page content that paint above a canvas, and the page image when
/// it was rastered on the window's GPU device.
#[derive(Clone, Default)]
struct FrameGpu {
    layers: Arc<[GpuLayer]>,
    overlays: Arc<[Option<OverlaySegment>]>,
    image: Option<Arc<GpuPageImage>>,
}

/// Result of painting one frame.
struct PaintedFrame {
    pixels: Option<ViewportPixels>,
    gpu: FrameGpu,
    /// The frame went to the compositor instead of being rastered here.
    compositor: Option<super::compositor::CompositorCommit>,
}

/// Three caller-provided buffers for the visible frame, a reader, and a writer.
pub struct ViewportBuffers {
    layout: RasterBufferLayout,
    storage: [ViewportSlot; 3],
    last_frame: Option<RendererViewportFrame>,
    version: u64,
    band_versions: Arc<[u64]>,
    /// Content cuts of the previous frame (see `gpu_layers::plan`).
    last_cuts: Vec<usize>,
    overlay_raster: OverlayRaster,
    /// The GPU page image of the previous frame. An identical snapshot (no
    /// damage) shows it again instead of rendering the page once more.
    last_gpu_image: Option<Arc<GpuPageImage>>,
    /// Splits compositor frames into layers (`ARIES_COMPOSITOR` not `0`).
    compositor: super::compositor::CompositorCommitBuilder,
}

impl ViewportBuffers {
    /// Returns the physical pixel layout required for this CSS viewport and DPR.
    pub fn layout_for(surface: ViewportSurface) -> Result<RasterBufferLayout> {
        Ok(raster_buffer_layout(
            surface.inner_width as f32,
            surface.inner_height as f32,
            surface.device_pixel_ratio as f32,
        )?)
    }

    /// Takes ownership of storage reserved by the caller. The writer initializes
    /// the bytes on first use, so vectors with reserved capacity are sufficient.
    pub fn new(layout: RasterBufferLayout, storage: [Vec<u8>; 3]) -> Result<Self> {
        anyhow::ensure!(
            storage
                .iter()
                .all(|bytes| bytes.capacity() >= layout.byte_len),
            "each viewport buffer must reserve at least {} bytes",
            layout.byte_len,
        );
        Ok(Self {
            layout,
            storage: storage.map(|bytes| ViewportSlot {
                bytes: Arc::new(PixelStorage::Heap(bytes)),
                versions: None,
            }),
            last_frame: None,
            version: 0,
            band_versions: vec![0; layout.height.div_ceil(VIEWPORT_BAND_HEIGHT) as usize].into(),
            last_cuts: Vec::new(),
            overlay_raster: OverlayRaster::default(),
            last_gpu_image: None,
            compositor: super::compositor::CompositorCommitBuilder::new(true),
        })
    }

    /// Like `new`, with pixel memory owned elsewhere (shared memory of a
    /// renderer process). Each storage must hold at least `layout.byte_len`
    /// bytes and be writable.
    pub fn new_external(
        layout: RasterBufferLayout,
        storage: [Box<dyn ExternalPixelStorage>; 3],
    ) -> Result<Self> {
        anyhow::ensure!(
            storage.iter().all(|bytes| bytes.bytes().len() >= layout.byte_len),
            "each viewport buffer must hold at least {} bytes",
            layout.byte_len,
        );
        Ok(Self {
            layout,
            storage: storage.map(|bytes| ViewportSlot {
                bytes: Arc::new(PixelStorage::External(bytes)),
                versions: None,
            }),
            last_frame: None,
            version: 0,
            band_versions: vec![0; layout.height.div_ceil(VIEWPORT_BAND_HEIGHT) as usize].into(),
            last_cuts: Vec::new(),
            overlay_raster: OverlayRaster::default(),
            last_gpu_image: None,
            // Pixels owned by another process: tiles are rastered on the CPU
            // there and sent to the browser.
            compositor: super::compositor::CompositorCommitBuilder::new(false),
        })
    }

    /// The layer contents of the latest compositor commits (a renderer
    /// process answers tile requests from it).
    pub fn compositor_store(&self) -> Arc<super::compositor::LayerContentStore> {
        Arc::clone(self.compositor.store())
    }

    fn paint(&mut self, frame: &RendererViewportFrame) -> Result<Option<PaintedFrame>> {
        let Some(snapshot) = &frame.snapshot else {
            self.last_frame = None;
            return Ok(None);
        };
        let snapshot: &PaintSnapshot = snapshot;
        // The compositor draws this frame: it is split into layers, and tiles
        // are rastered on demand from the stored layer contents.
        if frame.compositor.is_some()
            && let Some(commit) = self.compositor.build(frame)
        {
            self.last_frame = Some(frame.clone());
            let plan = gpu_layers::plan(snapshot);
            let gpu = FrameGpu { layers: plan.layers.into(), overlays: Arc::from([]), image: None };
            return Ok(Some(PaintedFrame { pixels: None, gpu, compositor: Some(commit) }));
        }
        // GPU canvases and content that paints above them: the page image is
        // cut into segments, the base is rastered here, the rest as overlays.
        let plan = gpu_layers::plan(snapshot);
        let segments = if plan.cuts.is_empty() {
            Vec::new()
        } else {
            gpu_layers::split(snapshot, &plan.cuts)
        };
        let base: &PaintSnapshot = segments.first().unwrap_or(snapshot);
        let overlays: Arc<[Option<OverlaySegment>]> = if segments.len() > 1 {
            self.overlay_raster.render(&segments).into()
        } else {
            Arc::from([])
        };
        let cuts_changed = plan.cuts != self.last_cuts;
        self.last_cuts = plan.cuts;
        let mut gpu = FrameGpu { layers: plan.layers.into(), overlays, image: None };
        let previous = self
            .last_frame
            .as_ref()
            .filter(|last| {
                last.document == frame.document && last.viewport_revision == frame.viewport_revision
            })
            .and_then(|last| last.snapshot.as_deref());
        let damage = match previous {
            Some(previous) if !cuts_changed => raster_damage_ranges(previous, snapshot, self.layout),
            _ => vec![0..self.layout.height],
        };
        let mut versions = Arc::clone(&self.band_versions);
        if !damage.is_empty() {
            self.version = self
                .version
                .checked_add(1)
                .context("viewport band version exhausted")?;
            let versions = Arc::make_mut(&mut versions);
            for span in &damage {
                if span.is_empty() {
                    continue;
                }
                let first = (span.start / VIEWPORT_BAND_HEIGHT) as usize;
                let limit = (span.end.div_ceil(VIEWPORT_BAND_HEIGHT) as usize).min(versions.len());
                // A span past the last band (a stale damage range after a
                // resize) must not index out of bounds.
                if let Some(bands) = versions.get_mut(first..limit) {
                    bands.fill(self.version);
                }
            }
        }
        // Rastered on the window's GPU device: no CPU pixels, no read-back.
        // Falls back to the CPU path whenever the GPU path is not possible.
        // Nothing changed since the previous frame: show the same image.
        if damage.is_empty()
            && let Some(image) = self.last_gpu_image.clone()
        {
            gpu.image = Some(image);
            self.last_frame = Some(frame.clone());
            return Ok(Some(PaintedFrame { pixels: None, gpu, compositor: None }));
        }
        if let Ok(Some(image)) = raster_snapshot_to_gpu(base) {
            let image = Arc::new(image);
            self.last_gpu_image = Some(Arc::clone(&image));
            gpu.image = Some(image);
            self.last_frame = Some(frame.clone());
            self.band_versions = versions;
            return Ok(Some(PaintedFrame { pixels: None, gpu, compositor: None }));
        }
        self.last_gpu_image = None;
        for slot in &mut self.storage {
            if let Some(storage) = Arc::get_mut(&mut slot.bytes) {
                let bytes = storage.writable(self.layout.byte_len)?;
                // A free slot may be older than the latest presented frame.
                // Track its actual pixels independently of the watch channel.
                let spans = rows_to_repaint(
                    slot.versions.take().as_deref(),
                    &versions,
                    self.layout.height,
                );
                let layout =
                    raster_snapshot_ranges_into(base, bytes, RasterPixelFormat::Bgra8, &spans)?;
                anyhow::ensure!(
                    layout == self.layout,
                    "snapshot and viewport buffer sizes differ"
                );
                slot.versions = Some(versions.clone());
                self.last_frame = Some(frame.clone());
                self.band_versions = versions.clone();
                return Ok(Some(PaintedFrame {
                    pixels: Some(ViewportPixels {
                        bytes: slot.bytes.clone(),
                        band_versions: versions,
                    }),
                    gpu,
                    compositor: None,
                }));
            }
        }
        anyhow::bail!("no writable viewport buffer")
    }
}

/// Spans of rows whose band version differs between a slot's pixels and the
/// newest frame. Neighbouring changed bands form one span.
fn rows_to_repaint(previous: Option<&[u64]>, next: &[u64], height: u32) -> Vec<Range<u32>> {
    let Some(previous) = previous else {
        return vec![0..height];
    };
    let mut spans: Vec<Range<u32>> = Vec::new();
    for (index, (a, b)) in previous.iter().zip(next).enumerate() {
        if a == b {
            continue;
        }
        let start = index as u32 * VIEWPORT_BAND_HEIGHT;
        let end = ((index as u32 + 1) * VIEWPORT_BAND_HEIGHT).min(height);
        match spans.last_mut() {
            Some(last) if last.end == start => last.end = end,
            _ => spans.push(start..end),
        }
    }
    spans
}

/// A readable view of the latest completed BGRA frame.
pub struct ViewportFrameRef<'a> {
    pub document: RendererDocumentLifecycleIdentity,
    pub viewport_revision: u64,
    pub sequence: u64,
    pub layout: RasterBufferLayout,
    pub pixels: Option<&'a [u8]>,
    /// Versions of successive full-width bands, valid for this viewport revision.
    pub band_versions: &'a [u64],
    /// Root scroll offset (x, y) in CSS px when this frame was painted.
    pub scroll_offset: (f64, f64),
    /// Largest root scroll offset (x, y) in CSS px, if known.
    pub scroll_range: Option<(f64, f64)>,
    /// GPU canvases (WebGL, WebGPU, video) drawn over the page image, back to front.
    pub gpu_layers: &'a [GpuLayer],
    /// Page content that paints above a GPU canvas, one entry per cut segment.
    pub gpu_overlays: &'a [Option<OverlaySegment>],
    /// The page image when it was rastered on the window's GPU device. Then
    /// `pixels` is `None`.
    pub gpu_image: Option<&'a Arc<GpuPageImage>>,
    /// The compositor draws this frame (no pixels, no page image).
    pub compositor: Option<&'a super::compositor::CompositorCommit>,
}

#[derive(Clone)]
struct ReadyFrame {
    document: RendererDocumentLifecycleIdentity,
    viewport_revision: u64,
    sequence: u64,
    layout: RasterBufferLayout,
    pixels: Option<ViewportPixels>,
    scroll_offset: (f64, f64),
    scroll_range: Option<(f64, f64)>,
    gpu: FrameGpu,
    compositor: Option<super::compositor::CompositorCommit>,
}

impl ReadyFrame {
    fn new(
        frame: &RendererViewportFrame,
        layout: RasterBufferLayout,
        pixels: Option<ViewportPixels>,
    ) -> Self {
        Self {
            document: frame.document,
            viewport_revision: frame.viewport_revision,
            sequence: frame.sequence,
            layout,
            pixels,
            scroll_offset: frame.scroll_offset,
            scroll_range: frame.scroll_range,
            gpu: FrameGpu::default(),
            compositor: None,
        }
    }

    fn with_gpu(mut self, gpu: FrameGpu) -> Self {
        self.gpu = gpu;
        self
    }

    fn with_compositor(mut self, commit: Option<super::compositor::CompositorCommit>) -> Self {
        self.compositor = commit;
        self
    }
}

#[derive(Default)]
struct OutputState {
    binding: u64,
    frame: Option<ReadyFrame>,
    cursor: Option<RendererViewportCursor>,
    display_tick_request: Option<u64>,
}

impl OutputState {
    fn advance_binding(&mut self) -> bool {
        self.binding += 1;
        let cleared =
            self.frame.is_some() || self.cursor.is_some() || self.display_tick_request.is_some();
        self.frame = None;
        self.cursor = None;
        self.display_tick_request = None;
        cleared
    }
}

/// Shared presentation endpoint for one tab. The watch channel carries only
/// invalidations. The pixels stay in the transferred storage until reused.
pub struct ViewportOutput {
    state: Mutex<OutputState>,
    reader: Mutex<()>,
    changes: watch::Sender<()>,
}

impl Default for ViewportOutput {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            reader: Mutex::default(),
            changes: watch::Sender::new(()),
        }
    }
}

/// A viewport frame painted by another process (a renderer process). The
/// pixels stay in `storage` (shared memory, BGRA rows of `width * 4` bytes);
/// nothing is copied. Dropping the storage tells the other process the slot
/// is free again.
pub struct ExternalFrame {
    pub document: RendererDocumentLifecycleIdentity,
    pub viewport_revision: u64,
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub storage: Box<dyn ExternalPixelStorage>,
    /// Version of each `VIEWPORT_BAND_HEIGHT` band; may be empty.
    pub band_versions: Vec<u64>,
    pub scroll_offset: (f64, f64),
    pub scroll_range: Option<(f64, f64)>,
}

/// A document identity for a document that lives in a renderer process. The
/// number comes from that process; equal numbers give equal identities.
pub fn remote_document_identity(number: u64) -> RendererDocumentLifecycleIdentity {
    let page_id = PageId::new_for_testing(1);
    RendererDocumentLifecycleIdentity {
        frame: RendererFrameToken { page_id },
        document: RendererDocumentToken::new_for_testing(page_id, number),
        epoch: RendererLifecycleEpoch(0),
    }
}

impl ViewportOutput {
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    pub fn cursor(&self) -> Option<RendererViewportCursor> {
        self.state.lock().cursor
    }

    pub fn display_tick_request(&self) -> Option<u64> {
        self.state.lock().display_tick_request
    }

    /// Reads a completed frame without waiting for rasterization. A callback
    /// pins one slot and does its work outside the output-state lock.
    pub fn read<R>(&self, read: impl FnOnce(ViewportFrameRef<'_>) -> R) -> Option<R> {
        let _reader = self.reader.try_lock()?;
        let frame = self.state.lock().frame.clone()?;
        Some(read(ViewportFrameRef {
            document: frame.document,
            viewport_revision: frame.viewport_revision,
            sequence: frame.sequence,
            layout: frame.layout,
            pixels: frame.pixels.as_ref().map(|pixels| pixels.bytes.as_slice()),
            band_versions: frame
                .pixels
                .as_ref()
                .map_or(&[], |pixels| pixels.band_versions.as_ref()),
            scroll_offset: frame.scroll_offset,
            scroll_range: frame.scroll_range,
            gpu_layers: &frame.gpu.layers,
            gpu_overlays: &frame.gpu.overlays,
            gpu_image: frame.gpu.image.as_ref(),
            compositor: frame.compositor.as_ref(),
        }))
    }

    /// Publishes a compositor commit made by another process (a renderer
    /// process): the tree, the animations and the raster that asks that
    /// process for tiles.
    pub fn publish_external_compositor(&self, commit: super::compositor::CompositorCommit) {
        let ready = ReadyFrame {
            document: commit.document,
            viewport_revision: commit.viewport_revision,
            sequence: commit.tree.epoch,
            layout: RasterBufferLayout { width: 0, height: 0, byte_len: 0 },
            pixels: None,
            scroll_offset: (0.0, 0.0),
            scroll_range: None,
            gpu: FrameGpu::default(),
            compositor: Some(commit),
        };
        self.state.lock().frame = Some(ready);
        self.changes.send_replace(());
    }

    /// Publishes a frame that another process painted, without copying it.
    /// Frames whose storage is smaller than `width * height * 4` are dropped.
    pub fn publish_external(&self, frame: ExternalFrame) {
        let byte_len = frame.width as usize * frame.height as usize * 4;
        if frame.width == 0 || frame.height == 0 || frame.storage.bytes().len() < byte_len {
            return;
        }
        let bytes = Arc::new(PixelStorage::External(frame.storage));
        let ready = ReadyFrame {
            document: frame.document,
            viewport_revision: frame.viewport_revision,
            sequence: frame.sequence,
            layout: RasterBufferLayout {
                width: frame.width,
                height: frame.height,
                byte_len,
            },
            pixels: Some(ViewportPixels {
                bytes,
                band_versions: frame.band_versions.into(),
            }),
            scroll_offset: frame.scroll_offset,
            scroll_range: frame.scroll_range,
            gpu: FrameGpu::default(),
            compositor: None,
        };
        self.state.lock().frame = Some(ready);
        self.changes.send_replace(());
    }

    /// The storage id and sequence of the shown frame when it lives in
    /// external storage, with a lease that keeps that storage from being repainted.
    pub fn lease_external(&self) -> Option<(u64, u64, ViewportFrameLease)> {
        let state = self.state.lock();
        let frame = state.frame.as_ref()?;
        let pixels = frame.pixels.as_ref()?;
        let id = pixels.bytes.external_id()?;
        Some((id, frame.sequence, ViewportFrameLease { _bytes: pixels.bytes.clone() }))
    }

    /// Sets the cursor reported by a renderer process.
    pub fn publish_external_cursor(&self, cursor: Option<RendererViewportCursor>) {
        let mut state = self.state.lock();
        if state.cursor != cursor {
            state.cursor = cursor;
            drop(state);
            self.changes.send_replace(());
        }
    }

    /// Sets the display-tick request reported by a renderer process.
    pub fn publish_external_display_tick_request(&self, request: Option<u64>) {
        let mut state = self.state.lock();
        if state.display_tick_request != request {
            state.display_tick_request = request;
            drop(state);
            self.changes.send_replace(());
        }
    }

    /// Removes the shown frame (the renderer process was replaced or ended).
    pub fn clear_external(&self) {
        let mut state = self.state.lock();
        let changed = state.frame.is_some()
            || state.display_tick_request.is_some()
            || state.cursor.is_some();
        state.frame = None;
        state.display_tick_request = None;
        state.cursor = None;
        drop(state);
        if changed {
            self.changes.send_replace(());
        }
    }

    fn bind(&self, display_tick_request: Option<u64>) -> u64 {
        let (binding, changed) = {
            let mut state = self.state.lock();
            let cleared = state.advance_binding();
            state.display_tick_request = display_tick_request;
            (state.binding, cleared || display_tick_request.is_some())
        };
        if changed {
            self.changes.send_replace(());
        }
        binding
    }

    fn unbind(&self, binding: u64) {
        let mut state = self.state.lock();
        if state.binding == binding {
            let cleared = state.advance_binding();
            drop(state);
            if cleared {
                self.changes.send_replace(());
            }
        }
    }

    fn publish_cursor(&self, binding: u64, cursor: Option<RendererViewportCursor>) {
        let mut state = self.state.lock();
        if state.binding == binding && state.cursor != cursor {
            state.cursor = cursor;
            drop(state);
            self.changes.send_replace(());
        }
    }

    fn publish_display_tick_request(&self, binding: u64, request: Option<u64>) {
        let mut state = self.state.lock();
        if state.binding == binding && state.display_tick_request != request {
            state.display_tick_request = request;
            drop(state);
            self.changes.send_replace(());
        }
    }

    fn publish(&self, binding: u64, frame: Option<ReadyFrame>) {
        let mut state = self.state.lock();
        if state.binding == binding && (state.frame.is_some() || frame.is_some()) {
            state.frame = frame;
            drop(state);
            self.changes.send_replace(());
        }
    }
}

/// Editor state associated with the subscribed viewport's painted document.
pub struct ViewportState {
    pub document: RendererDocumentLifecycleIdentity,
    pub sequence: u64,
    pub editor: Option<RendererViewportEditor>,
}

pub enum ViewportUpdate {
    StateChanged,
    ResourceChanged,
}

/// Keeps the buffer binding active and exposes viewport editing updates.
pub struct BufferedViewportFrames {
    frames: ViewportFrames,
    output: Arc<ViewportOutput>,
    binding: u64,
    rasterizer: JoinHandle<()>,
}

impl BufferedViewportFrames {
    pub async fn changed(&mut self) -> Result<ViewportUpdate, watch::error::RecvError> {
        loop {
            tokio::select! {
                update = self.frames.updates.changed() => return update.map(|()| ViewportUpdate::StateChanged),
                () = self.frames.resource_wake.notified() => return Ok(ViewportUpdate::ResourceChanged),
                cursor = self.frames.cursor.changed() => {
                    cursor?;
                    let cursor = *self.frames.cursor.borrow_and_update();
                    self.output.publish_cursor(self.binding, cursor);
                }
                request = self.frames.display_tick_requests.changed() => {
                    request?;
                    let request = *self.frames.display_tick_requests.borrow_and_update();
                    self.output.publish_display_tick_request(self.binding, request);
                }
            }
        }
    }

    pub fn latest_state(&mut self) -> Option<ViewportState> {
        self.frames
            .updates
            .borrow_and_update()
            .as_ref()
            .map(|frame| ViewportState {
                document: frame.document,
                sequence: frame.sequence,
                editor: frame.editor.clone(),
            })
    }
}

impl Drop for BufferedViewportFrames {
    fn drop(&mut self) {
        self.output.unbind(self.binding);
        self.rasterizer.abort();
    }
}

impl Page {
    /// Binds caller-provided pixel storage for the life of the returned subscription.
    pub async fn subscribe_viewport_buffer(
        &mut self,
        surface: ViewportSurface,
        viewport_revision: u64,
        buffers: ViewportBuffers,
        output: Arc<ViewportOutput>,
    ) -> Result<BufferedViewportFrames> {
        self.subscribe_viewport_buffer_with_pointer(
            surface,
            viewport_revision,
            None,
            buffers,
            output,
        )
        .await
    }

    /// Binds the buffers and the pointer's CSS coordinates to one viewport revision.
    pub async fn subscribe_viewport_buffer_with_pointer(
        &mut self,
        surface: ViewportSurface,
        viewport_revision: u64,
        initial_pointer_position: Option<(f64, f64)>,
        buffers: ViewportBuffers,
        output: Arc<ViewportOutput>,
    ) -> Result<BufferedViewportFrames> {
        anyhow::ensure!(
            buffers.layout == ViewportBuffers::layout_for(surface)?,
            "buffer layout does not match the viewport",
        );
        let mut frames = self
            .subscribe_viewport_frames_with_pointer(
                surface,
                viewport_revision,
                initial_pointer_position,
            )
            .await?;
        let binding = output.bind(*frames.display_tick_requests.borrow_and_update());
        let rasterizer = tokio::spawn(rasterize_frames(
            frames.updates.clone(),
            buffers,
            Arc::clone(&output),
            binding,
        ));
        Ok(BufferedViewportFrames {
            frames,
            output,
            binding,
            rasterizer,
        })
    }
}

async fn rasterize_frames(
    mut snapshots: watch::Receiver<Option<RendererViewportFrame>>,
    mut buffers: ViewportBuffers,
    output: Arc<ViewportOutput>,
    binding: u64,
) {
    let raster = RendererRasterStream::default();
    loop {
        let needs_raster = {
            let current = snapshots.borrow_and_update();
            let frame = current.as_ref();
            if frame.is_some_and(|frame| frame.snapshot.is_some()) {
                true
            } else {
                output.publish(
                    binding,
                    frame.map(|frame| ReadyFrame::new(frame, buffers.layout, None)),
                );
                false
            }
        };
        if needs_raster {
            let output = Arc::clone(&output);
            let job = async {
                raster
                    .submit(move || {
                        // The producer keeps replacing its watch value while
                        // another output has the worker. Sample at execution.
                        if output.state.lock().binding == binding {
                            let frame = snapshots.borrow_and_update().clone();
                            if let Some(frame) = frame {
                                match buffers.paint(&frame) {
                                    Ok(painted) => {
                                        let (pixels, gpu, commit) = match painted {
                                            Some(painted) => (painted.pixels, painted.gpu, painted.compositor),
                                            None => (None, FrameGpu::default(), None),
                                        };
                                        let current = snapshots.borrow();
                                        if current.as_ref().is_some_and(|current| {
                                            current.document == frame.document
                                                && current.viewport_revision
                                                    == frame.viewport_revision
                                        }) {
                                            output.publish(
                                                binding,
                                                Some(
                                                    ReadyFrame::new(&frame, buffers.layout, pixels)
                                                        .with_gpu(gpu)
                                                        .with_compositor(commit),
                                                ),
                                            );
                                        }
                                    }
                                    Err(error) => {
                                        tracing::warn!(%error, "could not paint viewport buffer");
                                    }
                                }
                            } else {
                                output.publish(binding, None);
                            }
                        }
                        (snapshots, buffers)
                    })?
                    .await
                    .context("viewport raster job was cancelled")
            }
            .await;
            match job {
                Ok(latest) => (snapshots, buffers) = latest,
                Err(error) => {
                    tracing::warn!(%error);
                    break;
                }
            }
        }
        if snapshots.changed().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_damage_checks_all_versions_of_a_stale_slot() {
        let height = 700;
        assert_eq!(rows_to_repaint(None, &[1, 2, 3], height), vec![0..700]);
        assert!(rows_to_repaint(Some(&[1, 2, 3]), &[1, 2, 3], height).is_empty());
        assert_eq!(
            rows_to_repaint(Some(&[1, 2, 3]), &[1, 5, 6], height),
            vec![256..700]
        );
        assert_eq!(
            rows_to_repaint(Some(&[1, 2, 3]), &[5, 2, 6], height),
            vec![0..256, 512..700]
        );
    }
}
