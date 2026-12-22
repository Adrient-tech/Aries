//! Tiling: large layers are cut into fixed-size tiles that are rastered on
//! demand around the visible area. A tile that is not ready is covered by the
//! low-resolution tile or by tiles of the previous raster scale; when there is
//! none, by the layer's background (checkerboard). While scrolling fast the
//! low-resolution tiles of the visible area are requested first.

use std::collections::HashMap;
use std::sync::Arc;

use crate::geometry::{Point, Rect, Size};
use crate::layer::{Content, Layer, LayerId, LayerTree};
use crate::raster::{RasterError, TileBuffer, TileJob, TileKey};

/// Edge of a tile in device pixels.
pub const TILE_PX: u32 = 512;
/// A low-resolution tile covers `LOW_FACTOR` times the width and height.
const LOW_FACTOR: i32 = 4;
/// How many tile requests may wait per frame.
const MAX_QUEUED: usize = 96;
/// A tile that failed this many times for one version is not requested again.
const MAX_FAILURES: u8 = 3;

pub fn quantize_scale(scale: f32) -> u32 {
    ((scale.clamp(0.05, 16.0)) * 64.0).round().max(1.0) as u32
}

fn level_scale(level: u8, scale_q: u32) -> f32 {
    let scale = scale_q as f32 / 64.0;
    if level == 0 { scale } else { (scale / LOW_FACTOR as f32).max(0.02) }
}

fn tile_css(level: u8, scale_q: u32) -> f32 {
    TILE_PX as f32 / level_scale(level, scale_q)
}

fn tile_rect(key: &TileKey, content: Size) -> Option<Rect> {
    let css = tile_css(key.level, key.scale_q);
    Rect::new(key.ix as f32 * css, key.iy as f32 * css, css, css)
        .intersect(Rect::from_size(content))
}

struct Tile {
    buffer: Option<Arc<TileBuffer>>,
    /// Content version the pixels show.
    buffer_version: u64,
    /// Version being rastered right now.
    pending: Option<u64>,
    failures: u8,
    failed_version: u64,
    last_used: u64,
}

struct LayerTiles {
    version: u64,
    document: u64,
    size: Size,
    scale_q: u32,
    previous_scale_q: Option<u32>,
    tiles: HashMap<TileKey, Tile>,
}

/// What to draw for part of a layer.
#[derive(Clone)]
pub enum TileDraw {
    /// The layer background where nothing else is ready.
    Checker { rect: Rect },
    Tile {
        /// Area in layer content space.
        rect: Rect,
        buffer: Arc<TileBuffer>,
        /// Source rectangle in the buffer, in its pixels.
        src: Rect,
    },
}

struct Wanted {
    class: u8,
    distance: f32,
    key: TileKey,
}

pub struct TileManager {
    budget: usize,
    layers: HashMap<LayerId, LayerTiles>,
    frame: u64,
    wanted: Vec<Wanted>,
    bytes: usize,
    /// Tiles being rastered or queued.
    in_flight: usize,
}

impl TileManager {
    pub fn new(budget: usize) -> Self {
        Self { budget, layers: HashMap::new(), frame: 0, wanted: Vec::new(), bytes: 0, in_flight: 0 }
    }

    /// Tiles handed to workers and not finished yet.
    pub fn in_flight(&self) -> usize {
        self.in_flight
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Applies a commit: drops layers that are gone, and for a changed content
    /// version marks the tiles that need raster again. A tile whose area the
    /// invalidation does not touch keeps its pixels and takes the new version.
    pub fn sync_tree(&mut self, tree: &LayerTree) {
        let alive: std::collections::HashSet<LayerId> = tree
            .layers
            .iter()
            .filter(|layer| matches!(layer.content, Content::Display { .. }))
            .map(|layer| layer.id)
            .collect();
        self.layers.retain(|id, _| alive.contains(id));
        for layer in &tree.layers {
            let Content::Display { version, invalidation } = &layer.content else {
                continue;
            };
            let size = layer.content_size;
            let entry = self.layers.entry(layer.id).or_insert_with(|| LayerTiles {
                version: *version,
                document: tree.document,
                size,
                scale_q: 0,
                previous_scale_q: None,
                tiles: HashMap::new(),
            });
            if entry.document != tree.document {
                entry.tiles.clear();
                entry.document = tree.document;
                entry.scale_q = 0;
                entry.previous_scale_q = None;
            }
            let size_changed = entry.size != size;
            entry.size = size;
            if entry.version != *version {
                let old = entry.version;
                entry.version = *version;
                match invalidation {
                    Some(rects) if !size_changed => {
                        for (key, tile) in &mut entry.tiles {
                            if tile.buffer_version != old {
                                continue;
                            }
                            let touched = tile_rect(key, size)
                                .is_none_or(|area| rects.iter().any(|r| r.intersect(area).is_some()));
                            if !touched {
                                tile.buffer_version = *version;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        self.recount();
    }

    fn recount(&mut self) {
        let mut bytes = 0;
        let mut in_flight = 0;
        for layer in self.layers.values() {
            for tile in layer.tiles.values() {
                bytes += tile.buffer.as_ref().map_or(0, |b| b.byte_len());
                in_flight += usize::from(tile.pending.is_some());
            }
        }
        self.bytes = bytes;
        self.in_flight = in_flight;
    }

    pub fn begin_frame(&mut self) {
        self.frame += 1;
        self.wanted.clear();
    }

    /// Chooses what to draw for `visible` (layer content space) and records
    /// which tiles to raster. `scale` is device pixels per CSS pixel. `fast`
    /// is set while the layer scrolls faster than high-resolution raster can follow.
    pub fn layer_draws(
        &mut self,
        layer: &Layer,
        visible: Rect,
        scale: f32,
        fast: bool,
        velocity: Point,
        out: &mut Vec<TileDraw>,
    ) -> bool {
        let Content::Display { version, .. } = &layer.content else {
            return false;
        };
        let frame = self.frame;
        let Some(entry) = self.layers.get_mut(&layer.id) else {
            return false;
        };
        let scale_q = quantize_scale(scale);
        if entry.scale_q != scale_q {
            if entry.scale_q != 0 {
                entry.previous_scale_q = Some(entry.scale_q);
            }
            entry.scale_q = scale_q;
        }
        let content = entry.size;
        let mut incomplete = false;
        let Some(visible) = visible.intersect(Rect::from_size(content)) else {
            return false;
        };

        // Draw order: checker under everything, then what is ready.
        out.push(TileDraw::Checker { rect: visible });
        let css = tile_css(0, scale_q);
        let (x0, x1, y0, y1) = tile_span(visible, css);
        for iy in y0..=y1 {
            for ix in x0..=x1 {
                let key = TileKey { layer: layer.id, level: 0, scale_q, ix, iy };
                let Some(rect) = tile_rect(&key, content) else { continue };
                if let Some(tile) = entry.tiles.get_mut(&key) {
                    tile.last_used = frame;
                }
                let ready = entry.tiles.get(&key).and_then(|t| t.buffer.clone());
                match ready {
                    Some(buffer) => {
                        let src = Rect::new(
                            0.0,
                            0.0,
                            (rect.width * level_scale(0, scale_q)).round().min(buffer.width as f32),
                            (rect.height * level_scale(0, scale_q)).round().min(buffer.height as f32),
                        );
                        out.push(TileDraw::Tile { rect, buffer, src });
                    }
                    None => {
                        incomplete = true;
                        push_fallbacks(entry, &key, rect, frame, out);
                    }
                }
                let dist = center_distance(rect, visible);
                self.wanted.push(Wanted { class: if fast { 1 } else { 0 }, distance: dist, key });
            }
        }

        // Low resolution tiles of the visible area: first in line while fast.
        let low_css = tile_css(1, scale_q);
        let (lx0, lx1, ly0, ly1) = tile_span(visible, low_css);
        for iy in ly0..=ly1 {
            for ix in lx0..=lx1 {
                let key = TileKey { layer: layer.id, level: 1, scale_q, ix, iy };
                self.wanted.push(Wanted {
                    class: if fast { 0 } else { 2 },
                    distance: tile_rect(&key, content).map_or(0.0, |r| center_distance(r, visible)),
                    key,
                });
            }
        }
        // Around the visible area: ahead in the scroll direction for high
        // resolution (not while fast), a wide ring in low resolution.
        if !fast {
            let ahead = Rect::new(
                visible.x - if velocity.x < 0.0 { visible.width } else { css * 0.5 },
                visible.y - if velocity.y < 0.0 { visible.height } else { css * 0.5 },
                visible.width
                    + if velocity.x < 0.0 { visible.width } else { css * 0.5 }
                    + if velocity.x > 0.0 { visible.width } else { css * 0.5 },
                visible.height
                    + if velocity.y < 0.0 { visible.height } else { css * 0.5 }
                    + if velocity.y > 0.0 { visible.height } else { css * 0.5 },
            );
            if let Some(ahead) = ahead.intersect(Rect::from_size(content)) {
                let (ax0, ax1, ay0, ay1) = tile_span(ahead, css);
                for iy in ay0..=ay1 {
                    for ix in ax0..=ax1 {
                        if (x0..=x1).contains(&ix) && (y0..=y1).contains(&iy) {
                            continue;
                        }
                        let key = TileKey { layer: layer.id, level: 0, scale_q, ix, iy };
                        self.wanted.push(Wanted {
                            class: 3,
                            distance: tile_rect(&key, content).map_or(0.0, |r| center_distance(r, visible)),
                            key,
                        });
                    }
                }
            }
        }
        let ring = Rect::new(
            visible.x - visible.width,
            visible.y - 2.0 * visible.height,
            visible.width * 3.0,
            visible.height * 5.0,
        );
        if let Some(ring) = ring.intersect(Rect::from_size(content)) {
            let (rx0, rx1, ry0, ry1) = tile_span(ring, low_css);
            for iy in ry0..=ry1 {
                for ix in rx0..=rx1 {
                    if (lx0..=lx1).contains(&ix) && (ly0..=ly1).contains(&iy) {
                        continue;
                    }
                    let key = TileKey { layer: layer.id, level: 1, scale_q, ix, iy };
                    self.wanted.push(Wanted {
                        class: 4,
                        distance: tile_rect(&key, content).map_or(0.0, |r| center_distance(r, visible)),
                        key,
                    });
                }
            }
        }
        // Content version the frame draws; stale tiles still draw, new ones follow.
        let _ = version;
        incomplete
    }

    /// Ends the frame: returns the tiles to raster, most urgent first, and
    /// evicts tiles above the memory budget (least recently drawn first).
    pub fn end_frame(&mut self, document: u64, per_frame_limit: usize) -> Vec<TileJob> {
        let mut wanted = std::mem::take(&mut self.wanted);
        wanted.sort_by(|a, b| {
            a.class
                .cmp(&b.class)
                .then(a.distance.partial_cmp(&b.distance).unwrap_or(std::cmp::Ordering::Equal))
        });
        let frame = self.frame;
        let mut jobs = Vec::new();
        for want in wanted {
            if jobs.len() >= per_frame_limit.min(MAX_QUEUED) {
                break;
            }
            let Some(entry) = self.layers.get_mut(&want.key.layer) else { continue };
            let version = entry.version;
            let size = entry.size;
            let Some(rect) = tile_rect(&want.key, size) else { continue };
            let tile = entry.tiles.entry(want.key).or_insert(Tile {
                buffer: None,
                buffer_version: 0,
                pending: None,
                failures: 0,
                failed_version: 0,
                last_used: frame,
            });
            tile.last_used = frame;
            if tile.buffer.is_some() && tile.buffer_version == version {
                continue;
            }
            if tile.pending.is_some() {
                continue;
            }
            if tile.failures >= MAX_FAILURES && tile.failed_version == version {
                continue;
            }
            let scale = level_scale(want.key.level, want.key.scale_q);
            let width = (rect.width * scale).ceil().max(1.0) as u32;
            let height = (rect.height * scale).ceil().max(1.0) as u32;
            tile.pending = Some(version);
            jobs.push(TileJob { key: want.key, document, version, rect, scale, width, height });
        }
        self.recount();
        self.evict(frame);
        jobs
    }

    fn evict(&mut self, frame: u64) {
        if self.bytes <= self.budget {
            return;
        }
        let mut candidates: Vec<(u64, LayerId, TileKey, usize)> = Vec::new();
        for (id, layer) in &self.layers {
            for (key, tile) in &layer.tiles {
                if tile.pending.is_none()
                    && tile.last_used < frame
                    && let Some(buffer) = &tile.buffer
                {
                    candidates.push((tile.last_used, *id, *key, buffer.byte_len()));
                }
            }
        }
        candidates.sort_by_key(|c| c.0);
        for (_, id, key, len) in candidates {
            if self.bytes <= self.budget {
                break;
            }
            if let Some(layer) = self.layers.get_mut(&id) {
                layer.tiles.remove(&key);
                self.bytes = self.bytes.saturating_sub(len);
            }
        }
    }

    /// Takes back a job that was queued but never started, so the next plan can reorder it.
    pub fn unqueue(&mut self, job: &TileJob) {
        if let Some(tile) = self
            .layers
            .get_mut(&job.key.layer)
            .and_then(|entry| entry.tiles.get_mut(&job.key))
            && tile.pending == Some(job.version)
        {
            tile.pending = None;
        }
    }

    /// A worker finished a job.
    pub fn complete(&mut self, job: &TileJob, result: Result<TileBuffer, RasterError>) {
        let Some(entry) = self.layers.get_mut(&job.key.layer) else { return };
        if entry.document != job.document {
            return;
        }
        let Some(tile) = entry.tiles.get_mut(&job.key) else { return };
        tile.pending = None;
        match result {
            Ok(buffer) if buffer.validate() => {
                tile.buffer = Some(Arc::new(buffer));
                tile.buffer_version = job.version;
                tile.failures = 0;
            }
            Ok(_) => {
                tile.failures += 1;
                tile.failed_version = job.version;
            }
            Err(RasterError::Stale) => {}
            Err(RasterError::Failed(_)) => {
                tile.failures += 1;
                tile.failed_version = job.version;
            }
        }
        self.recount();
    }

    /// True while a visible or nearby tile still waits for raster.
    pub fn busy(&self) -> bool {
        self.in_flight > 0
    }

    /// Largest raster scale in use for tests and diagnostics.
    pub fn scale_of(&self, layer: LayerId) -> Option<u32> {
        self.layers.get(&layer).map(|l| l.scale_q).filter(|s| *s != 0)
    }
}

fn center_distance(rect: Rect, visible: Rect) -> f32 {
    let (cx, cy) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    let (vx, vy) = (visible.x + visible.width / 2.0, visible.y + visible.height / 2.0);
    ((cx - vx).powi(2) + (cy - vy).powi(2)).sqrt()
}

fn tile_span(rect: Rect, css: f32) -> (i32, i32, i32, i32) {
    let x0 = (rect.x / css).floor() as i32;
    let y0 = (rect.y / css).floor() as i32;
    // The right edge belongs to the tile on its left.
    let x1 = ((rect.right() / css).ceil() as i32 - 1).max(x0);
    let y1 = ((rect.bottom() / css).ceil() as i32 - 1).max(y0);
    (x0, x1, y0, y1)
}

/// Covers a tile area that has no high-resolution pixels with the low
/// resolution tile of the same scale, else with tiles of the previous scale.
fn push_fallbacks(entry: &mut LayerTiles, key: &TileKey, rect: Rect, frame: u64, out: &mut Vec<TileDraw>) {
    let low_key = TileKey {
        layer: key.layer,
        level: 1,
        scale_q: key.scale_q,
        ix: key.ix.div_euclid(LOW_FACTOR),
        iy: key.iy.div_euclid(LOW_FACTOR),
    };
    if let Some(tile) = entry.tiles.get_mut(&low_key)
        && let Some(buffer) = tile.buffer.clone()
        && let Some(low_rect) = tile_rect(&low_key, entry.size)
    {
        tile.last_used = frame;
        let s = level_scale(1, key.scale_q);
        let src = Rect::new((rect.x - low_rect.x) * s, (rect.y - low_rect.y) * s, rect.width * s, rect.height * s);
        out.push(TileDraw::Tile { rect, buffer, src });
        return;
    }
    let Some(previous) = entry.previous_scale_q else { return };
    let css = tile_css(0, previous);
    let (x0, x1, y0, y1) = tile_span(rect, css);
    let s = level_scale(0, previous);
    for iy in y0..=y1 {
        for ix in x0..=x1 {
            let old_key = TileKey { layer: key.layer, level: 0, scale_q: previous, ix, iy };
            let Some(old_rect) = tile_rect(&old_key, entry.size) else { continue };
            let Some(tile) = entry.tiles.get_mut(&old_key) else { continue };
            let Some(buffer) = tile.buffer.clone() else { continue };
            tile.last_used = frame;
            let Some(part) = old_rect.intersect(rect) else { continue };
            let src = Rect::new((part.x - old_rect.x) * s, (part.y - old_rect.y) * s, part.width * s, part.height * s);
            out.push(TileDraw::Tile { rect: part, buffer, src });
        }
    }
}
