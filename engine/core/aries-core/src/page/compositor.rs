//! Turns viewport frames into compositor commits, and rasters their tiles.
//!
//! The page paints the viewport plus an overscan band in document
//! coordinates (`RendererCompositorFrame`). Layout records which stacking
//! contexts may be layers (`PaintSnapshot::layers`). Here, off the page
//! thread, the snapshot is split: each promoted box's fragment range becomes
//! its own layer content (in the box's own space, its opacity taken out), the
//! rest is the root layer (document coordinates). A layer whose fragments are
//! unchanged keeps its version, so its tiles are not rastered again.
//!
//! Tiles are rastered from the stored layer content: on the window's GPU
//! device through `raster_snapshot_region_to_gpu` / `raster_snapshot_to_gpu`
//! when possible, else on the CPU.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use aries_compositor::animation::{
    AnimationSpec, Direction, Easing, Fill, Keyframe, Property, TransformList, TransformOp, Value,
};
use aries_compositor::layer::{MainThreadReasons, ScrollRequest, Sticky};
use aries_compositor::raster::{GpuTile, RasterError, TileBuffer, TileJob, TilePixels, TileRaster};
use aries_compositor::{
    Color, Content, Layer, LayerId, LayerTree, Point, Position, Rect, ScrollProps, Scrollbars,
    Size, Transform,
};
use aries_gpu_layer::GpuPageImage;
use aries_layout::{
    PaintCaptureSurface, PaintFragment, PaintLayerKind, PaintSnapshot,
    PaintTransform2D,
};
use aries_renderer_v8::{
    RendererCompositorAnimation, RendererCompositorProperty, RendererCompositorValue,
    RendererDocumentLifecycleIdentity, RendererViewportFrame,
};
use parking_lot::Mutex;

/// Id of the root (document) layer. Other layers use their box's key.
pub const ROOT_LAYER: LayerId = LayerId(0);

/// Pixels of one stored layer content.
pub struct LayerContent {
    /// Fragments in snapshot-surface CSS px.
    pub snapshot: PaintSnapshot,
    /// Position of the snapshot surface's top-left corner in the layer's
    /// content space.
    pub offset: (f32, f32),
    /// Area of the content space the snapshot covers (the rest is not painted yet).
    pub coverage: Rect,
}

/// Layer contents by `(layer, version)`, shared by the commit builder and
/// the tile raster.
#[derive(Default)]
pub struct LayerContentStore {
    entries: Mutex<HashMap<(LayerId, u64), Arc<LayerContent>>>,
}

impl LayerContentStore {
    pub fn insert(&self, layer: LayerId, version: u64, content: Arc<LayerContent>) {
        self.entries.lock().insert((layer, version), content);
    }

    pub fn get(&self, layer: LayerId, version: u64) -> Option<Arc<LayerContent>> {
        self.entries.lock().get(&(layer, version)).cloned()
    }

    /// Keeps the given versions and the one before each (tiles of the
    /// previous version may still be in flight).
    fn retain(&self, live: &HashMap<LayerId, u64>) {
        self.entries.lock().retain(|(layer, version), _| {
            live.get(layer).is_some_and(|current| *version + 1 >= *current && *version <= *current)
        });
    }

    pub fn clear(&self) {
        self.entries.lock().clear();
    }
}

/// A GPU-rastered tile: the texture stays alive (and out of the raster
/// ring) while the compositor may draw it.
pub struct GpuTileImage(pub Arc<GpuPageImage>);

impl GpuTile for GpuTileImage {
    fn byte_len(&self) -> usize {
        self.0.width as usize * self.0.height as usize * 4
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Rasters tiles from a [`LayerContentStore`].
pub struct SnapshotTileRaster {
    store: Arc<LayerContentStore>,
    /// Try the window's GPU device first (only in the browser process).
    gpu: bool,
}

impl SnapshotTileRaster {
    pub fn new(store: Arc<LayerContentStore>, gpu: bool) -> Self {
        Self { store, gpu }
    }
}

impl TileRaster for SnapshotTileRaster {
    fn raster(&self, job: &TileJob) -> Result<TileBuffer, RasterError> {
        let content = self
            .store
            .get(job.key.layer, job.version)
            .ok_or(RasterError::Stale)?;
        raster_tile(&content, job, self.gpu)
    }

    fn arbitrary_scale(&self) -> bool {
        true
    }
}

/// Rasters one tile of a layer content. A tile whose area is not covered
/// yet is `Stale`: the compositor shows a lower-resolution tile or the
/// layer background until the page has painted that area.
pub fn raster_tile(content: &LayerContent, job: &TileJob, gpu: bool) -> Result<TileBuffer, RasterError> {
    let covered = job
        .rect
        .intersect(content.coverage)
        .is_some_and(|inside| (inside.width - job.rect.width).abs() < 0.5 && (inside.height - job.rect.height).abs() < 0.5);
    if !covered {
        return Err(RasterError::Stale);
    }
    let local_x = job.rect.x - content.offset.0;
    let local_y = job.rect.y - content.offset.1;
    let same_scale = (content.snapshot.surface.device_scale - job.scale).abs() < 1e-3;
    let x = (local_x * job.scale).round();
    let y = (local_y * job.scale).round();
    let region = (same_scale && x >= 0.0 && y >= 0.0).then(|| aries_paint::GpuRasterRegion {
        x: x as u32,
        y: y as u32,
        width: job.width,
        height: job.height,
    });
    let gpu_usable = !matches!(
        aries_paint::gpu_raster_status(),
        aries_paint::GpuRasterStatus::Disabled | aries_paint::GpuRasterStatus::Failed
    );
    if gpu && gpu_usable {
        // Same scale as the stored content: the region API culls by itself.
        if let Some(region) = region {
            if let Ok(Some(image)) = aries_paint::raster_snapshot_region_to_gpu(&content.snapshot, region) {
                return Ok(TileBuffer {
                    width: image.width,
                    height: image.height,
                    pixels: TilePixels::Gpu(Arc::new(GpuTileImage(Arc::new(image)))),
                });
            }
        }
        let tile = tile_snapshot(&content.snapshot, local_x, local_y, job);
        if let Ok(Some(image)) = aries_paint::raster_snapshot_to_gpu(&tile) {
            return Ok(TileBuffer {
                width: image.width,
                height: image.height,
                pixels: TilePixels::Gpu(Arc::new(GpuTileImage(Arc::new(image)))),
            });
        }
        if let Some(region) = region {
            return raster_cpu_region(&content.snapshot, region);
        }
        return raster_cpu(&tile);
    }
    if let Some(region) = region {
        return raster_cpu_region(&content.snapshot, region);
    }
    raster_cpu(&tile_snapshot(&content.snapshot, local_x, local_y, job))
}

fn tile_snapshot(source: &PaintSnapshot, x: f32, y: f32, job: &TileJob) -> PaintSnapshot {
    let width = job.width as f32 / job.scale;
    let height = job.height as f32 / job.scale;
    let mut tile = PaintSnapshot::new(source.viewport, source.canvas_color);
    tile.surface = PaintCaptureSurface::new(width, height, job.scale);
    tile.content_size = aries_layout::PaintSize::new(width, height);
    tile.fonts = source.fonts.clone();
    tile.images = source.images.clone();
    tile.svg_images = source.svg_images.clone();
    let shift = PaintTransform2D::translation(-x, -y);
    tile.fragments = source
        .fragments
        .iter()
        .cloned()
        .map(|mut fragment| {
            fragment.transform_by(shift);
            fragment
        })
        .collect();
    tile
}

fn raster_cpu_region(
    snapshot: &PaintSnapshot,
    region: aries_paint::GpuRasterRegion,
) -> Result<TileBuffer, RasterError> {
    let byte_len = (region.width as usize)
        .checked_mul(region.height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| RasterError::Failed("tile buffer size overflow".to_owned()))?;
    let mut pixels = vec![0u8; byte_len];
    let layout = aries_paint::raster_snapshot_region_into(
        snapshot,
        &mut pixels,
        aries_paint::RasterPixelFormat::Bgra8,
        region,
    )
    .map_err(|error| RasterError::Failed(error.to_string()))?;
    Ok(TileBuffer {
        width: layout.width,
        height: layout.height,
        pixels: TilePixels::Bgra(pixels),
    })
}

fn raster_cpu(tile: &PaintSnapshot) -> Result<TileBuffer, RasterError> {
    let layout = aries_paint::raster_buffer_layout(
        tile.surface.css_width,
        tile.surface.css_height,
        tile.surface.device_scale,
    )
    .map_err(|error| RasterError::Failed(error.to_string()))?;
    let mut pixels = vec![0u8; layout.byte_len];
    aries_paint::raster_snapshot_ranges_into(
        tile,
        &mut pixels,
        aries_paint::RasterPixelFormat::Bgra8,
        &[0..layout.height],
    )
    .map_err(|error| RasterError::Failed(error.to_string()))?;
    Ok(TileBuffer {
        width: layout.width,
        height: layout.height,
        pixels: TilePixels::Bgra(pixels),
    })
}

/// One commit: the layer tree, the animations the compositor runs, and the
/// raster that draws the tree's tiles.
#[derive(Clone)]
pub struct CompositorCommit {
    pub document: RendererDocumentLifecycleIdentity,
    pub viewport_revision: u64,
    pub tree: Arc<LayerTree>,
    pub animations: Arc<[AnimationSpec]>,
    pub raster: Arc<dyn TileRaster>,
    pub store: Arc<LayerContentStore>,
    /// Document position and CSS size of the snapshot surface the frame was
    /// painted on (GPU canvases are placed in it). Zero for remote commits.
    pub capture_origin: (f32, f32),
    pub capture_size: (f32, f32),
}

struct LayerVersion {
    version: u64,
    content: Arc<LayerContent>,
}

/// Builds commits from frames, keeping layer versions between frames.
pub struct CompositorCommitBuilder {
    store: Arc<LayerContentStore>,
    raster: Arc<dyn TileRaster>,
    versions: HashMap<LayerId, LayerVersion>,
    next_version: u64,
    epoch: u64,
    document: Option<RendererDocumentLifecycleIdentity>,
    /// Numbers documents for the compositor (a new number drops its state).
    document_serial: u64,
    last_tree: Option<Arc<LayerTree>>,
    /// Inner scroller offsets in the last commit; a change is the page's own
    /// scroll and goes to the compositor as a request.
    scroll_offsets: HashMap<LayerId, (f32, f32)>,
    next_request: u64,
}

impl CompositorCommitBuilder {
    pub fn new(gpu: bool) -> Self {
        let store = Arc::new(LayerContentStore::default());
        let raster: Arc<dyn TileRaster> = Arc::new(SnapshotTileRaster::new(Arc::clone(&store), gpu));
        Self {
            store,
            raster,
            versions: HashMap::new(),
            next_version: 0,
            epoch: 0,
            document: None,
            document_serial: 0,
            last_tree: None,
            scroll_offsets: HashMap::new(),
            next_request: 0,
        }
    }

    pub fn store(&self) -> &Arc<LayerContentStore> {
        &self.store
    }

    /// The commit for a frame; `None` when the frame is not a compositor frame.
    pub fn build(&mut self, frame: &RendererViewportFrame) -> Option<CompositorCommit> {
        let facts = frame.compositor.as_ref()?;
        let snapshot = frame.snapshot.as_deref()?;
        if self.document != Some(frame.document) {
            self.document = Some(frame.document);
            self.document_serial += 1;
            self.versions.clear();
            self.store.clear();
            self.last_tree = None;
        }
        let animated: HashSet<u64> = facts.animations.iter().map(|animation| animation.layer_key).collect();
        let origin = (facts.origin.0 as f32, facts.origin.1 as f32);
        let scroll = (frame.scroll_offset.0 as f32, frame.scroll_offset.1 as f32);
        let plan = plan_layers(snapshot, &animated);

        let mut layers = Vec::with_capacity(plan.len() + 1);
        let mut live = HashMap::new();
        // Root: everything not lifted into a promoted layer, in document coordinates.
        let root_fragments = gather(snapshot, 0..snapshot.fragments.len(), &plan, None);
        let surface = snapshot.surface;
        let mut root_content = PaintSnapshot::new(snapshot.viewport, snapshot.canvas_color);
        copy_resources(snapshot, &mut root_content);
        root_content.surface = surface;
        root_content.content_size = aries_layout::PaintSize::new(surface.css_width, surface.css_height);
        root_content.fragments = root_fragments;
        let document_size = Size::new(
            snapshot.content_size.width.max(snapshot.viewport.css_width as f32),
            snapshot.content_size.height.max(snapshot.viewport.css_height as f32),
        );
        let coverage = Rect::new(origin.0, origin.1, surface.css_width, surface.css_height)
            .intersect(Rect::from_size(document_size))
            .unwrap_or_default();
        let root_version = self.version_for(
            ROOT_LAYER,
            LayerContent { snapshot: root_content, offset: origin, coverage },
        );
        live.insert(ROOT_LAYER, root_version.0);
        let viewport = Size::new(snapshot.viewport.css_width as f32, snapshot.viewport.css_height as f32);
        let max = frame.scroll_range.map_or(
            Point::new(
                (document_size.width - viewport.width).max(0.0),
                (document_size.height - viewport.height).max(0.0),
            ),
            |range| Point::new(range.0 as f32, range.1 as f32),
        );
        let mut root = Layer::new(ROOT_LAYER, None, Rect::from_size(viewport));
        root.content_size = document_size;
        root.clips_children = true;
        root.background = color(snapshot.canvas_color);
        root.content = Content::Display { version: root_version.0, invalidation: root_version.1 };
        root.scroll = Some(ScrollProps {
            offset: Point::new(scroll.0, scroll.1),
            min: Point::ZERO,
            max,
            allow_x: max.x > 0.0,
            allow_y: max.y > 0.0,
            chain_x: false,
            chain_y: false,
            smooth: false,
            main_thread: MainThreadReasons::NONE,
            snap: snap_points(snapshot, 0),
            anchor: facts
                .scroll_anchor
                .map(|(key, top)| aries_compositor::layer::ScrollAnchorHint { key, top }),
            request: facts.scroll_request.map(|request| ScrollRequest {
                id: request.id,
                offset: Point::new(request.offset.0 as f32, request.offset.1 as f32),
                smooth: request.smooth,
            }),
        });
        root.scrollbars = Some(Scrollbars {
            vertical: max.y > 0.0,
            horizontal: max.x > 0.0,
            thickness: 8.0,
            min_thumb: 24.0,
            thumb: Color(0x8c00_0000),
            track: Color::TRANSPARENT,
        });
        let mut blocking: Vec<Rect> = facts
            .blocking_wheel
            .iter()
            .map(|rect| Rect::new(rect[0], rect[1], rect[2], rect[3]))
            .collect();
        if facts.blocks_whole_page {
            blocking.push(Rect::from_size(document_size));
        }
        // Inner scroll containers scroll on the page thread.
        let composited: HashSet<u64> = plan
            .iter()
            .map(|planned| &snapshot.layers[planned.record])
            .filter(|record| record.kind == PaintLayerKind::Scroller)
            .map(|record| record.key)
            .collect();
        blocking.extend(
            snapshot
                .scrollers
                .iter()
                .filter(|scroller| !composited.contains(&scroller.key))
                .map(|scroller| Rect::new(scroller.rect.x + origin.0, scroller.rect.y + origin.1, scroller.rect.width, scroller.rect.height)),
        );
        root.blocking_wheel = blocking;
        layers.push(root);

        for (index, planned) in plan.iter().enumerate() {
            let record = &snapshot.layers[planned.record];
            let id = LayerId(record.key);
            if let (PaintLayerKind::Scroller, Some(scroll)) = (record.kind, record.scroll.as_ref()) {
                // Scrolled content: the runs under its own clip, without that
                // clip, in scroll-content coordinates.
                let mut fragments = Vec::new();
                for hole in &planned.holes {
                    // A run re-pushed inside a descendant layer is that
                    // layer's content, not the scroller's.
                    let in_descendant = plan.iter().enumerate().any(|(other, inner)| {
                        is_plan_descendant(&plan, other, index) && {
                            let range = &snapshot.layers[inner.record].fragments;
                            snapshot.layers[inner.record].kind != PaintLayerKind::Scroller
                                && range.start <= hole.start
                                && hole.end <= range.end
                        }
                    });
                    if in_descendant {
                        continue;
                    }
                    if hole.len() >= 2 {
                        // Nested scrollers' runs are their own layers.
                        fragments.extend(gather(snapshot, hole.start + 1..hole.end - 1, &plan, Some(index)));
                    }
                }
                let shift = PaintTransform2D::translation(scroll.offset.x - scroll.port.x, scroll.offset.y - scroll.port.y);
                for fragment in &mut fragments {
                    fragment.transform_by(shift);
                }
                let size = Size::new(
                    scroll.content_size.width.max(scroll.port.width),
                    scroll.content_size.height.max(scroll.port.height),
                );
                let mut content = PaintSnapshot::new(snapshot.viewport, snapshot.canvas_color);
                copy_resources(snapshot, &mut content);
                content.canvas_color = aries_layout::PaintColor::new(0.0, 0.0, 0.0, 0.0);
                // The capture only has what lay inside its band.
                let band = Rect::new(-scroll.port.x + scroll.offset.x, -scroll.port.y + scroll.offset.y, surface.css_width, surface.css_height);
                let coverage = band.intersect(Rect::from_size(size)).unwrap_or_default();
                content.surface = PaintCaptureSurface::new(size.width.min(16384.0), size.height.min(16384.0), surface.device_scale);
                content.content_size = aries_layout::PaintSize::new(size.width, size.height);
                content.fragments = fragments;
                let version = self.version_for(id, LayerContent { snapshot: content, offset: (0.0, 0.0), coverage });
                live.insert(id, version.0);
                let previous = self.scroll_offsets.insert(id, (scroll.offset.x, scroll.offset.y));
                let request = (previous.is_some_and(|before| before != (scroll.offset.x, scroll.offset.y))).then(|| {
                    self.next_request += 1;
                    ScrollRequest { id: self.next_request, offset: Point::new(scroll.offset.x, scroll.offset.y), smooth: false }
                });
                // Placed in its parent's content space: the page's (document)
                // for a top-level scroller, the enclosing scroller's scroll
                // space, or the enclosing layer's own box space.
                let port = rect(scroll.port);
                let (parent_id, bounds) = match planned.parent {
                    None => (ROOT_LAYER, port.translate(Point::new(origin.0, origin.1))),
                    Some(parent) => {
                        let parent_record = &snapshot.layers[plan[parent].record];
                        let placed = match (parent_record.kind, parent_record.scroll.as_ref()) {
                            (PaintLayerKind::Scroller, Some(outer)) => {
                                port.translate(Point::new(outer.offset.x - outer.port.x, outer.offset.y - outer.port.y))
                            }
                            _ => {
                                let local = to_compositor(plan[parent].local);
                                match local.invert() {
                                    Some(inverse) => {
                                        let ink = inverse.map_rect(rect(parent_record.bounds));
                                        Transform::translation(-ink.x, -ink.y).after(&inverse).map_rect(port)
                                    }
                                    None => port,
                                }
                            }
                        };
                        (LayerId(parent_record.key), placed)
                    }
                };
                let mut layer = Layer::new(id, Some(parent_id), bounds);
                layer.content_size = size;
                layer.clips_children = true;
                layer.content = Content::Display { version: version.0, invalidation: version.1 };
                layer.hit_testable = true;
                layer.scroll = Some(ScrollProps {
                    offset: Point::new(scroll.offset.x, scroll.offset.y),
                    min: Point::new(scroll.min.x, scroll.min.y),
                    max: Point::new(scroll.max.x, scroll.max.y),
                    allow_x: scroll.allow_x,
                    allow_y: scroll.allow_y,
                    chain_x: scroll.chain_x,
                    chain_y: scroll.chain_y,
                    smooth: false,
                    main_thread: MainThreadReasons::NONE,
                    request,
                    snap: snap_points(snapshot, record.key),
                    anchor: facts
                        .inner_scroll_anchors
                        .iter()
                        .find(|(scroller, _, _)| *scroller == record.key)
                        .map(|(_, key, top)| aries_compositor::layer::ScrollAnchorHint { key: *key, top: *top }),
                });
                layer.scrollbars = Some(Scrollbars {
                    vertical: scroll.max.y > scroll.min.y,
                    horizontal: scroll.max.x > scroll.min.x,
                    thickness: 8.0,
                    min_thumb: 24.0,
                    thumb: Color(0x8c00_0000),
                    track: Color::TRANSPARENT,
                });
                layers.push(layer);
                continue;
            }
            // The box's own space: box-local coordinates, shifted so the ink
            // box starts at 0,0.
            let local = planned.local;
            let Some(inverse) = to_compositor(local).invert() else { continue };
            let mut ink = inverse.map_rect(rect(record.bounds));
            if animated.contains(&record.key) && record.size.width > 0.0 && record.size.height > 0.0 {
                if inverse.b.abs() > 1e-4 || inverse.c.abs() > 1e-4 {
                    ink = Rect::new(0.0, 0.0, record.size.width, record.size.height);
                } else {
                    let snap64 = |v: f32| (v * 64.0).round() / 64.0;
                    ink = Rect::new(snap64(ink.x), snap64(ink.y), snap64(ink.width), snap64(ink.height));
                }
            }
            let content_space = Transform::translation(-ink.x, -ink.y).after(&inverse);
            let mut fragments = gather(snapshot, record.fragments.clone(), &plan, Some(index));
            if let Some(opacity_at) = record.opacity_fragment
                && let Some(position) = opacity_at.checked_sub(record.fragments.start)
                && let Some(PaintFragment::PushLayer { opacity, .. }) = fragments.get_mut(position)
            {
                *opacity = 1.0;
            }
            let shift = from_compositor(content_space);
            for fragment in &mut fragments {
                fragment.transform_by(shift);
            }
            let mut content = PaintSnapshot::new(snapshot.viewport, snapshot.canvas_color);
            copy_resources(snapshot, &mut content);
            content.canvas_color = aries_layout::PaintColor::new(0.0, 0.0, 0.0, 0.0);
            content.surface = PaintCaptureSurface::new(ink.width.max(1.0), ink.height.max(1.0), surface.device_scale);
            content.content_size = aries_layout::PaintSize::new(ink.width.max(1.0), ink.height.max(1.0));
            content.fragments = fragments;
            let content_size = Size::new(ink.width.max(1.0), ink.height.max(1.0));
            let version = self.version_for(
                id,
                LayerContent { snapshot: content, offset: (0.0, 0.0), coverage: Rect::from_size(content_size) },
            );
            live.insert(id, version.0);

            // Placement in the parent's content space (see the module docs
            // in G2-compositor.md for the derivation).
            let (parent_id, parent_ink, parent_local) = match planned.parent {
                Some(parent) => {
                    let parent_record = &snapshot.layers[plan[parent].record];
                    let parent_local = to_compositor(plan[parent].local);
                    let parent_ink = parent_local
                        .invert()
                        .map(|inverse| inverse.map_rect(rect(parent_record.bounds)))
                        .unwrap_or_default();
                    (LayerId(parent_record.key), Point::new(parent_ink.x, parent_ink.y), Some(to_compositor(plan[parent].own)))
                }
                None => (ROOT_LAYER, Point::ZERO, None),
            };
            let pre = to_compositor(planned.pre);
            // Child pre-space in the parent's box-local space (or document).
            let d = match (planned.parent, parent_local) {
                (Some(parent), Some(parent_own)) => {
                    let parent_pre = to_compositor(plan[parent].pre);
                    parent_own
                        .invert()
                        .and_then(|own_inverse| parent_pre.invert().map(|pre_inverse| own_inverse.after(&pre_inverse).after(&pre)))
                        .unwrap_or(pre)
                }
                _ => Transform::translation(origin.0, origin.1).after(&pre),
            };
            let fixed = record.kind == PaintLayerKind::Fixed && planned.parent.is_none();
            // Under a scroller layer the child lives in the scroller's
            // scroll-content space: capture-surface position shifted the same
            // way as the scroller's own content.
            let scroller_parent = planned.parent.and_then(|parent| {
                let parent_record = &snapshot.layers[plan[parent].record];
                (parent_record.kind == PaintLayerKind::Scroller).then_some(parent_record.scroll.as_ref()).flatten()
            });
            let mut bounds_origin = match scroller_parent {
                Some(outer) => {
                    let placed = pre.map_point(Point::new(ink.x, ink.y));
                    Point::new(
                        placed.x + outer.offset.x - outer.port.x,
                        placed.y + outer.offset.y - outer.port.y,
                    )
                }
                None => Point::new(d.e - parent_ink.x + ink.x, d.f - parent_ink.y + ink.y),
            };
            if fixed {
                // Fixed boxes are placed in viewport coordinates.
                bounds_origin = Point::new(bounds_origin.x - scroll.0, bounds_origin.y - scroll.1);
            }
            let mut layer = Layer::new(
                id,
                Some(parent_id),
                Rect::new(bounds_origin.x, bounds_origin.y, content_size.width, content_size.height),
            );
            layer.content_size = content_size;
            layer.transform = to_compositor(planned.own);
            layer.transform_origin = Point::new(-ink.x, -ink.y);
            layer.opacity = if record.opacity_fragment.is_some() { record.opacity } else { 1.0 };
            layer.content = Content::Display { version: version.0, invalidation: version.1 };
            layer.will_change = record.kind == PaintLayerKind::WillChange || animated.contains(&record.key);
            layer.hit_testable = false;
            layer.position = if fixed {
                Position::Fixed
            } else if let (PaintLayerKind::Sticky, Some(sticky)) = (record.kind, record.sticky) {
                // The snapshot shows the box displaced for the capture's
                // scroll offset; the compositor places it from its normal
                // position and applies the displacement from the scroller's
                // own offset every frame. Constraints live in the space of the
                // scroller the box sticks to: document coordinates for the
                // root, scroll-content coordinates for an inner scroller. The
                // layer's bounds stay in its parent's space (any chain of
                // translated layers in between); the compositor converts them.
                // Constraints are on the border box and the layer is the ink
                // box, so they move by the ink box's overhang (box-local, the
                // border box being 0,0 to size there).
                let space = match sticky.scroller {
                    Some(inner) => snapshot
                        .layers
                        .iter()
                        .find(|layer| layer.key == inner.key)
                        .and_then(|layer| layer.scroll.as_ref())
                        .map(|outer| (outer.offset.x - outer.port.x, outer.offset.y - outer.port.y)),
                    None => Some(origin),
                };
                match space {
                    Some((shift_x, shift_y)) => {
                        let (normal, container, top, right, bottom, left) = match sticky.scroller {
                            Some(inner) => (
                                inner.normal_origin,
                                rect(inner.container),
                                inner.top,
                                inner.right,
                                inner.bottom,
                                inner.left,
                            ),
                            None => (
                                sticky.normal_origin,
                                rect(sticky.container).translate(Point::new(origin.0, origin.1)),
                                sticky.top,
                                sticky.right,
                                sticky.bottom,
                                sticky.left,
                            ),
                        };
                        let border = rect(record.border_box).translate(Point::new(shift_x, shift_y));
                        let applied = Point::new(border.x - normal.x, border.y - normal.y);
                        let (before_x, before_y) = (ink.x, ink.y);
                        let (after_x, after_y) = (ink.right() - record.size.width, ink.bottom() - record.size.height);
                        layer.bounds.x -= applied.x;
                        layer.bounds.y -= applied.y;
                        Position::Sticky(Sticky {
                            top: top.map(|top| top + before_y),
                            right: right.map(|right| right - after_x),
                            bottom: bottom.map(|bottom| bottom - after_y),
                            left: left.map(|left| left + before_x),
                            container: Rect::new(
                                container.x + before_x,
                                container.y + before_y,
                                container.width - before_x + after_x,
                                container.height - before_y + after_y,
                            ),
                        })
                    }
                    None => Position::Normal,
                }
            } else {
                Position::Normal
            };
            layers.push(layer);
        }
        self.store.retain(&live);
        self.versions.retain(|layer, _| live.contains_key(layer));

        let layer_ids: HashSet<u64> = layers.iter().map(|layer| layer.id.0).collect();
        let opacity_layers: HashSet<u64> = layers
            .iter()
            .filter(|layer| layer.opacity < 1.0 || plan_has_own_opacity(snapshot, &plan, layer.id.0))
            .map(|layer| layer.id.0)
            .collect();
        let animations: Arc<[AnimationSpec]> = facts
            .animations
            .iter()
            .filter(|animation| layer_ids.contains(&animation.layer_key))
            .filter(|animation| {
                animation.property != RendererCompositorProperty::Opacity
                    || opacity_layers.contains(&animation.layer_key)
                    || own_opacity_strippable(snapshot, animation.layer_key)
            })
            .filter_map(animation_spec)
            .collect();
        let document = self.document_serial;
        let mut tree = LayerTree {
            epoch: self.epoch + 1,
            document,
            viewport,
            device_scale: surface.device_scale,
            background: color(snapshot.canvas_color),
            keyboard_target: Some(ROOT_LAYER),
            keyboard_scroll: facts.keyboard_scroll,
            scroll_locked: facts.scroll_locked,
            layers,
        };
        if tree.validate().is_err() {
            // A range mix-up must not take the page down: draw it unlayered.
            tree.layers.truncate(1);
        }
        let changed = self.last_tree.as_deref().is_none_or(|last| !same_tree(last, &tree));
        let tree = if changed {
            self.epoch = tree.epoch;
            let tree = Arc::new(tree);
            self.last_tree = Some(Arc::clone(&tree));
            tree
        } else {
            Arc::clone(self.last_tree.as_ref().expect("an unchanged tree has a last tree"))
        };
        Some(CompositorCommit {
            document: frame.document,
            viewport_revision: frame.viewport_revision,
            tree,
            animations,
            raster: Arc::clone(&self.raster),
            store: Arc::clone(&self.store),
            capture_origin: origin,
            capture_size: (surface.css_width, surface.css_height),
        })
    }

    /// The version for this content: the same as before when the fragments
    /// are equal, else a new one with the damaged area when it is known.
    fn version_for(&mut self, layer: LayerId, content: LayerContent) -> (u64, Option<Vec<Rect>>) {
        if let Some(previous) = self.versions.get(&layer)
            && previous.content.offset == content.offset
            && previous.content.snapshot.surface == content.snapshot.surface
            && previous.content.snapshot.fragments == content.snapshot.fragments
        {
            return (previous.version, None);
        }
        let invalidation = self.versions.get(&layer).and_then(|previous| {
            let same_space = previous.content.offset == content.offset
                && previous.content.snapshot.surface == content.snapshot.surface;
            if !same_space {
                return None;
            }
            let layout = aries_paint::raster_buffer_layout(
                content.snapshot.surface.css_width,
                content.snapshot.surface.css_height,
                content.snapshot.surface.device_scale,
            )
            .ok()?;
            let scale = content.snapshot.surface.device_scale.max(f32::EPSILON);
            Some(
                aries_paint::raster_damage_ranges(&previous.content.snapshot, &content.snapshot, layout)
                    .into_iter()
                    .map(|rows| {
                        Rect::new(
                            content.offset.0,
                            content.offset.1 + rows.start as f32 / scale,
                            content.snapshot.surface.css_width,
                            (rows.end - rows.start) as f32 / scale,
                        )
                    })
                    .collect(),
            )
        });
        self.next_version += 1;
        let version = self.next_version;
        let content = Arc::new(content);
        self.store.insert(layer, version, Arc::clone(&content));
        self.versions.insert(layer, LayerVersion { version, content });
        (version, invalidation)
    }
}

/// A promoted layer of the plan.
struct PlannedLayer {
    record: usize,
    /// Fragment ranges lifted out of the parent: the whole stacking context,
    /// or for a scroll container the runs under its own overflow clip.
    holes: Vec<std::ops::Range<usize>>,
    /// Index in the plan of the promoted layer that encloses it.
    parent: Option<usize>,
    /// Box pre-transform space to capture surface.
    pre: PaintTransform2D,
    /// The box's own transform.
    own: PaintTransform2D,
    /// Box-local to capture surface (`pre * own`).
    local: PaintTransform2D,
}

/// Picks the layer records that become layers: fixed, sticky and
/// `will-change` boxes always, other transformed or translucent boxes while
/// the compositor animates them. A box whose space is not a plain
/// translation of its parent layer's space stays part of the parent.
fn plan_layers(snapshot: &PaintSnapshot, animated: &HashSet<u64>) -> Vec<PlannedLayer> {
    let count = snapshot.fragments.len();
    let mut plan: Vec<PlannedLayer> = Vec::new();
    for (index, record) in snapshot.layers.iter().enumerate() {
        let promoted = match record.kind {
            PaintLayerKind::Fixed | PaintLayerKind::Sticky | PaintLayerKind::WillChange => true,
            PaintLayerKind::Effect => animated.contains(&record.key),
            // Scrolled by the compositor when its scrolling content can be
            // separated from its frame (background, border stay with the
            // parent). The content is every run under its overflow clip.
            PaintLayerKind::Scroller => {
                !record.chunks.is_empty()
                    && record.own_transform == PaintTransform2D::IDENTITY
                    && record.opacity_fragment.is_none()
                    && record.opacity >= 1.0
                    && record.chunks.iter().all(|chunk| chunk.end <= count && chunk.len() >= 2 && balanced(&snapshot.fragments[chunk.clone()]))
            }
        };
        if !promoted || record.fragments.end > count || record.fragments.is_empty() {
            continue;
        }
        if record.kind != PaintLayerKind::Scroller && !balanced(&snapshot.fragments[record.fragments.clone()]) {
            continue;
        }
        let holes = if record.kind == PaintLayerKind::Scroller {
            record.chunks.clone()
        } else {
            vec![record.fragments.clone()]
        };
        plan.push(PlannedLayer {
            record: index,
            holes,
            parent: None,
            pre: record.pre_transform,
            own: record.own_transform,
            local: record.pre_transform.concatenate(record.own_transform),
        });
    }
    // Order outer first by span start, then nesting depth by containment.
    plan.sort_by_key(|planned| {
        let span = record_span(&snapshot.layers[planned.record]);
        (span.start, std::cmp::Reverse(span.end))
    });
    for child in 0..plan.len() {
        let inner = &snapshot.layers[plan[child].record];
        plan[child].parent = (0..child)
            .rev()
            .find(|&candidate| encloses(&snapshot.layers[plan[candidate].record], inner));
    }
    // A scroller's content scrolls with it, so a layer drawn from inside its
    // clip (not a layer that holds the scroller) cannot be placed under it:
    // the clip is re-pushed inside that layer's own range. Such scrollers, and
    // scrollers inside a scroll container that stays on the page thread, keep
    // page-thread scrolling.
    let mut keep = vec![true; plan.len()];
    for (index, planned) in plan.iter().enumerate() {
        let record = &snapshot.layers[planned.record];
        if record.kind != PaintLayerKind::Scroller {
            continue;
        }
        let blocked_by_layer = plan.iter().enumerate().any(|(other_index, other)| {
            let layer = &snapshot.layers[other.record];
            // A layer inside the scroller (a sticky box, a will-change box,
            // any chain of them) becomes a descendant layer of it, placed in
            // its scroll-content space, so its re-pushed clip runs do not
            // block the scroller.
            let descendant = is_plan_descendant(&plan, other_index, index);
            layer.kind != PaintLayerKind::Scroller
                && !descendant
                && !layer.fragments.contains(&record.origin)
                && record.chunks.iter().any(|chunk| layer.fragments.start <= chunk.start && chunk.end <= layer.fragments.end)
        });
        keep[index] = !blocked_by_layer;
    }
    // Keep only layers whose placement is a translation of the parent's space.
    for index in 0..plan.len() {
        let pre = to_compositor(plan[index].pre);
        let relative = match plan[index].parent {
            Some(parent) => to_compositor(plan[parent].local)
                .invert()
                .map(|inverse| inverse.after(&pre)),
            None => Some(pre),
        };
        let translation = relative.is_some_and(|relative| {
            (relative.a - 1.0).abs() < 1e-4
                && relative.b.abs() < 1e-4
                && relative.c.abs() < 1e-4
                && (relative.d - 1.0).abs() < 1e-4
        });
        let parent_kept = plan[index].parent.is_none_or(|parent| keep[parent]);
        keep[index] = keep[index] && translation && parent_kept && to_compositor(plan[index].local).invert().is_some();
    }
    // A scroller inside a scroll container that is not composited would be
    // clipped by something the compositor does not scroll.
    loop {
        let mut changed = false;
        for index in 0..plan.len() {
            let record = &snapshot.layers[plan[index].record];
            if !keep[index] || record.kind != PaintLayerKind::Scroller {
                continue;
            }
            let under_page_scroller = snapshot.layers.iter().enumerate().any(|(other, outer)| {
                outer.kind == PaintLayerKind::Scroller
                    && outer.key != record.key
                    && !plan.iter().enumerate().any(|(p, planned)| planned.record == other && keep[p])
                    && inside_chunks(outer, record)
            });
            if under_page_scroller {
                keep[index] = false;
                changed = true;
            }
        }
        for index in 0..plan.len() {
            if keep[index] && plan[index].parent.is_some_and(|parent| !keep[parent]) {
                keep[index] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // An inner sticky box needs its scroll container as its layer parent;
    // otherwise it stays in whatever layer paints it (page-thread sticky).
    loop {
        let mut changed = false;
        for index in 0..plan.len() {
            let record = &snapshot.layers[plan[index].record];
            if !keep[index] || record.kind != PaintLayerKind::Sticky {
                continue;
            }
            let target = record.sticky.and_then(|sticky| sticky.scroller).map(|scroller| scroller.key);
            // Walk up: every layer in between must be kept and not a
            // scroller; the first scroller met must be the one the box sticks
            // to (none for the root scroller).
            let mut parent_ok = true;
            let mut found = target.is_none();
            let mut at = plan[index].parent;
            let mut steps = 0;
            while let Some(parent) = at {
                steps += 1;
                if !keep[parent] || steps > plan.len() {
                    parent_ok = false;
                    break;
                }
                let parent_record = &snapshot.layers[plan[parent].record];
                if parent_record.kind == PaintLayerKind::Scroller {
                    found = target == Some(parent_record.key);
                    break;
                }
                at = plan[parent].parent;
            }
            let parent_ok = parent_ok && found;
            if !parent_ok {
                keep[index] = false;
                changed = true;
            }
        }
        for index in 0..plan.len() {
            if keep[index] && plan[index].parent.is_some_and(|parent| !keep[parent]) {
                keep[index] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut remap = vec![None; plan.len()];
    let mut kept = Vec::new();
    for (index, planned) in plan.into_iter().enumerate() {
        if keep[index] {
            remap[index] = Some(kept.len());
            kept.push(planned);
        }
    }
    for planned in &mut kept {
        planned.parent = planned.parent.and_then(|parent| remap[parent]);
    }
    kept
}

/// Fragment span of a record: for a scroller from its first run to its last.
fn record_span(record: &aries_layout::PaintLayerRecord) -> std::ops::Range<usize> {
    if record.kind == PaintLayerKind::Scroller
        && let (Some(start), Some(end)) = (
            record.chunks.iter().map(|chunk| chunk.start).min(),
            record.chunks.iter().map(|chunk| chunk.end).max(),
        )
    {
        return start..end;
    }
    record.fragments.clone()
}

/// Every run of `inner` lies strictly inside one run of the scroller `outer`.
fn inside_chunks(outer: &aries_layout::PaintLayerRecord, inner: &aries_layout::PaintLayerRecord) -> bool {
    let runs: Vec<std::ops::Range<usize>> = if inner.kind == PaintLayerKind::Scroller {
        inner.chunks.clone()
    } else {
        vec![inner.fragments.clone()]
    };
    !runs.is_empty()
        && runs
            .iter()
            .all(|run| outer.chunks.iter().any(|chunk| chunk.start < run.start && run.end < chunk.end))
}

/// `outer` is the layer that holds `inner`: a scroller holds what lies in its
/// runs, another layer holds what lies in its range (a scroller only when it
/// starts painting there).
fn encloses(outer: &aries_layout::PaintLayerRecord, inner: &aries_layout::PaintLayerRecord) -> bool {
    if outer.kind == PaintLayerKind::Scroller {
        return inside_chunks(outer, inner);
    }
    if inner.kind == PaintLayerKind::Scroller {
        return outer.fragments.contains(&inner.origin)
            && inner.chunks.iter().all(|chunk| outer.fragments.start <= chunk.start && chunk.end <= outer.fragments.end);
    }
    outer.fragments.start <= inner.fragments.start && inner.fragments.end <= outer.fragments.end && outer.fragments != inner.fragments
}

fn plan_has_own_opacity(snapshot: &PaintSnapshot, plan: &[PlannedLayer], key: u64) -> bool {
    plan.iter()
        .any(|planned| snapshot.layers[planned.record].key == key && snapshot.layers[planned.record].opacity_fragment.is_some())
}

/// An opacity animation can run when the box's own opacity is applied by
/// one `PushLayer` the compositor takes out, or when the box has none at all.
fn own_opacity_strippable(snapshot: &PaintSnapshot, key: u64) -> bool {
    snapshot.layers.iter().any(|record| {
        record.key == key && (record.opacity_fragment.is_some() || record.opacity >= 1.0)
    })
}

fn balanced(fragments: &[PaintFragment]) -> bool {
    let mut depth = 0i64;
    for fragment in fragments {
        match fragment {
            PaintFragment::PushLayer { .. } | PaintFragment::PushClip { .. } => depth += 1,
            PaintFragment::PopLayer => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// Fragments of `range`, without the ranges of promoted layers directly
/// inside it (they are drawn as their own layers).
fn gather(
    snapshot: &PaintSnapshot,
    range: std::ops::Range<usize>,
    plan: &[PlannedLayer],
    owner: Option<usize>,
) -> Vec<PaintFragment> {
    let mut holes: Vec<std::ops::Range<usize>> = plan
        .iter()
        .enumerate()
        .filter(|(index, planned)| planned.parent == owner || drawn_outside_scroller_runs(snapshot, plan, *index))
        .flat_map(|(_, planned)| planned.holes.iter().cloned())
        .filter(|hole| hole.start >= range.start && hole.end <= range.end && *hole != range)
        .collect();
    holes.sort_by_key(|hole| hole.start);
    // The overflow clip of an enclosing composited scroller, re-pushed inside
    // this layer's range: the scroller layer clips on the compositor, so the
    // pushed clip (fixed at the capture's scroll offset) is left out.
    let skip: HashSet<usize> = owner.map_or_else(HashSet::new, |owner| scroller_clip_runs(snapshot, plan, owner));
    let mut out = Vec::with_capacity(range.len());
    let mut at = range.start;
    let copy = |out: &mut Vec<PaintFragment>, span: std::ops::Range<usize>| {
        for position in span {
            if !skip.contains(&position) {
                out.push(snapshot.fragments[position].clone());
            }
        }
    };
    for hole in holes {
        if hole.start < at {
            continue;
        }
        copy(&mut out, at..hole.start);
        at = hole.end;
    }
    copy(&mut out, at..range.end);
    out
}

/// Whether plan entry `child` has `ancestor` on its plan parent chain.
fn is_plan_descendant(plan: &[PlannedLayer], child: usize, ancestor: usize) -> bool {
    let mut at = plan[child].parent;
    let mut steps = 0;
    while let Some(parent) = at {
        if parent == ancestor {
            return true;
        }
        steps += 1;
        if steps > plan.len() {
            return false;
        }
        at = plan[parent].parent;
    }
    false
}

/// The nearest plan ancestor of `index` that is a scroll container.
fn plan_scroller_ancestor(snapshot: &PaintSnapshot, plan: &[PlannedLayer], index: usize) -> Option<usize> {
    let mut at = plan[index].parent;
    let mut steps = 0;
    while let Some(parent) = at {
        if snapshot.layers[plan[parent].record].kind == PaintLayerKind::Scroller {
            return Some(parent);
        }
        steps += 1;
        if steps > plan.len() {
            return None;
        }
        at = plan[parent].parent;
    }
    None
}

/// A non-scroller layer whose direct plan parent is a scroller but whose
/// stacking context is not inside any of that scroller's clip runs (the clip
/// was re-pushed inside the context). Whoever paints that part of the
/// fragments must leave the layer out: it is drawn by the compositor under
/// the scroller.
fn drawn_outside_scroller_runs(snapshot: &PaintSnapshot, plan: &[PlannedLayer], index: usize) -> bool {
    let record = &snapshot.layers[plan[index].record];
    if record.kind == PaintLayerKind::Scroller {
        return false;
    }
    let Some(parent) = plan[index].parent else { return false };
    let parent_record = &snapshot.layers[plan[parent].record];
    parent_record.kind == PaintLayerKind::Scroller
        && !parent_record
            .chunks
            .iter()
            .any(|chunk| chunk.start <= record.fragments.start && record.fragments.end <= chunk.end)
}

/// Fragment positions of the `PushClip`/`PopLayer` pairs of every composited
/// scroller above `index` that lie inside its range.
fn scroller_clip_runs(snapshot: &PaintSnapshot, plan: &[PlannedLayer], index: usize) -> HashSet<usize> {
    let record = &snapshot.layers[plan[index].record];
    let mut out = HashSet::new();
    if record.kind == PaintLayerKind::Scroller {
        return out;
    }
    let mut at = plan_scroller_ancestor(snapshot, plan, index);
    let mut steps = 0;
    while let Some(scroller) = at {
        for chunk in &snapshot.layers[plan[scroller].record].chunks {
            if chunk.len() >= 2 && record.fragments.start <= chunk.start && chunk.end <= record.fragments.end {
                out.insert(chunk.start);
                out.insert(chunk.end - 1);
            }
        }
        steps += 1;
        if steps > plan.len() {
            break;
        }
        at = plan_scroller_ancestor(snapshot, plan, scroller);
    }
    out
}

fn snap_points(snapshot: &PaintSnapshot, key: u64) -> Option<aries_compositor::snap::SnapPoints> {
    snapshot.snaps.iter().find(|snap| snap.key == key).map(|snap| aries_compositor::snap::SnapPoints {
        mandatory: snap.mandatory,
        x: snap.x.clone(),
        y: snap.y.clone(),
        port: snap.port,
    })
}

fn copy_resources(from: &PaintSnapshot, to: &mut PaintSnapshot) {
    to.fonts = from.fonts.clone();
    to.images = from.images.clone();
    to.svg_images = from.svg_images.clone();
}

/// Equal for the compositor: everything but the epoch.
fn same_tree(a: &LayerTree, b: &LayerTree) -> bool {
    a.document == b.document
        && a.viewport == b.viewport
        && a.device_scale == b.device_scale
        && a.background == b.background
        && a.keyboard_target == b.keyboard_target
        && a.keyboard_scroll == b.keyboard_scroll
        && a.scroll_locked == b.scroll_locked
        && a.layers == b.layers
}

fn to_compositor(transform: PaintTransform2D) -> Transform {
    let [a, b, c, d, e, f] = transform.coefficients;
    Transform { a: a as f32, b: b as f32, c: c as f32, d: d as f32, e: e as f32, f: f as f32 }
}

fn from_compositor(transform: Transform) -> PaintTransform2D {
    PaintTransform2D::new([
        f64::from(transform.a),
        f64::from(transform.b),
        f64::from(transform.c),
        f64::from(transform.d),
        f64::from(transform.e),
        f64::from(transform.f),
    ])
}

fn rect(rect: aries_layout::PaintRect) -> Rect {
    Rect::new(rect.x, rect.y, rect.width, rect.height)
}

fn color(color: aries_layout::PaintColor) -> Color {
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u32;
    let [r, g, b, a] = color.components();
    Color(byte(a) << 24 | byte(r) << 16 | byte(g) << 8 | byte(b))
}

fn animation_spec(animation: &RendererCompositorAnimation) -> Option<AnimationSpec> {
    let property = match animation.property {
        RendererCompositorProperty::Transform => Property::Transform,
        RendererCompositorProperty::Opacity => Property::Opacity,
    };
    let keyframes: Vec<Keyframe> = animation
        .samples
        .iter()
        .filter_map(|(offset, value)| {
            let value = match (value, property) {
                (RendererCompositorValue::Transform(m), Property::Transform) => {
                    Value::Transform(TransformList(vec![TransformOp::Matrix(Transform {
                        a: m[0] as f32,
                        b: m[1] as f32,
                        c: m[2] as f32,
                        d: m[3] as f32,
                        e: m[4] as f32,
                        f: m[5] as f32,
                    })]))
                }
                (RendererCompositorValue::Opacity(opacity), Property::Opacity) => Value::Opacity(*opacity),
                _ => return None,
            };
            Some(Keyframe { offset: offset.clamp(0.0, 1.0), value, easing: Easing::Linear })
        })
        .collect();
    let spec = AnimationSpec {
        id: animation.id,
        layer: LayerId(animation.layer_key),
        property,
        keyframes,
        duration: animation.duration,
        delay: animation.delay,
        end_delay: animation.end_delay,
        iterations: animation.iterations,
        iteration_start: animation.iteration_start,
        direction: match animation.direction {
            1 => Direction::Reverse,
            2 => Direction::Alternate,
            3 => Direction::AlternateReverse,
            _ => Direction::Normal,
        },
        fill: match animation.fill {
            1 => Fill::Forwards,
            2 => Fill::Backwards,
            3 => Fill::Both,
            _ => Fill::None,
        },
        playback_rate: animation.playback_rate,
        easing: Easing::Linear,
        current_time: animation.current_time,
        paused: animation.paused,
        composite: match animation.composite {
            1 => aries_compositor::animation::Composite::Add,
            2 => aries_compositor::animation::Composite::Accumulate,
            _ => aries_compositor::animation::Composite::Replace,
        },
        order: animation.order,
        timeline: animation.timeline.map(|timeline| aries_compositor::animation::ScrollTimeline {
            source: LayerId(timeline.scroller),
            vertical: timeline.vertical,
            start: timeline.start as f32,
            end: timeline.end as f32,
            scale: timeline.scale,
        }),
    };
    spec.validate().is_ok().then_some(spec)
}
