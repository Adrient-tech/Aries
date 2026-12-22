//! Layer geometry for one moment (scroll offsets and animations applied) and
//! the frame description the window draws.

use std::collections::HashMap;
use std::sync::Arc;

use crate::animation::AnimatedState;
use crate::geometry::{Point, Rect, Transform};
use crate::layer::{Color, Content, Layer, LayerId, LayerTree, Position};
use crate::raster::TileBuffer;
use crate::scroll::{Axis, scrollbar_rects};
use crate::tiles::{TileDraw, TileManager};

/// Placement of every layer, computed from the tree, the compositor's scroll
/// offsets and the animated values.
pub struct Geometry {
    pub index: HashMap<LayerId, usize>,
    pub parent: Vec<Option<usize>>,
    /// Layer-local space (origin at the top-left of the bounds) to viewport.
    pub world: Vec<Transform>,
    /// Content (scroll) space to viewport.
    pub content_world: Vec<Transform>,
    /// Clip in viewport space; `None` = only the viewport.
    pub clip: Vec<Option<Rect>>,
    pub hidden: Vec<bool>,
    pub opacity: Vec<f32>,
    /// Device-independent scale the layer is drawn at, animations' largest scale included.
    pub raster_scale: Vec<f32>,
}

pub struct Dynamic<'a> {
    pub scroll: &'a dyn Fn(LayerId) -> Option<Point>,
    /// Edge stretch of a scroller (elastic overscroll), drawn as extra scroll.
    pub overscroll: &'a dyn Fn(LayerId) -> Point,
    pub animated: &'a HashMap<LayerId, AnimatedState>,
    pub animation_max_scale: &'a dyn Fn(LayerId) -> Option<f32>,
}

impl Geometry {
    pub fn compute(tree: &LayerTree, dynamic: &Dynamic<'_>) -> Self {
        let count = tree.layers.len();
        let mut geometry = Self {
            index: HashMap::with_capacity(count),
            parent: Vec::with_capacity(count),
            world: Vec::with_capacity(count),
            content_world: Vec::with_capacity(count),
            clip: Vec::with_capacity(count),
            hidden: Vec::with_capacity(count),
            opacity: Vec::with_capacity(count),
            raster_scale: Vec::with_capacity(count),
        };
        // Nearest scrolling ancestor of each layer, for sticky positioning.
        let mut scroller: Vec<Option<usize>> = Vec::with_capacity(count);
        // Whether a layer's placement is a still translation that may sit on
        // whole device pixels. An animated transform (or anything under one)
        // keeps its exact value so the animation stays smooth.
        let mut snappable: Vec<bool> = Vec::with_capacity(count);
        // Content space to viewport before device-pixel snapping. Sticky
        // offsets through intermediate layers are measured on these, so the
        // snapping of two spaces never adds a 1px wobble.
        let mut raw_content: Vec<Transform> = Vec::with_capacity(count);
        let device_scale = if tree.device_scale.is_finite() && tree.device_scale > 0.0 { tree.device_scale } else { 1.0 };
        for (i, layer) in tree.layers.iter().enumerate() {
            geometry.index.insert(layer.id, i);
            let parent = layer.parent.and_then(|id| geometry.index.get(&id).copied());
            geometry.parent.push(parent);
            let anim = dynamic.animated.get(&layer.id).copied().unwrap_or_default();
            let transform = anim.transform.unwrap_or(layer.transform);
            let local = layer.local_transform(&transform);
            let nearest_scroller = parent.and_then(|p| {
                if tree.layers[p].scroll.is_some() { Some(p) } else { scroller[p] }
            });
            let offset = match &layer.position {
                Position::Sticky(sticky) => {
                    let shift = nearest_scroller
                        .and_then(|s| {
                            let s_layer = &tree.layers[s];
                            let at = (dynamic.scroll)(s_layer.id).unwrap_or(Point::ZERO);
                            // The box's bounds are in its parent layer's content
                            // space; the constraints are in the scroller's. Any
                            // layers in between (will-change, effect, other
                            // sticky boxes) are translations of it, so the
                            // shift is the same in both spaces once the bounds
                            // are moved by that translation.
                            let delta = match parent {
                                Some(p) if p != s => {
                                    let between = raw_content[s].invert()?.after(&raw_content[p]);
                                    if !between.is_axis_aligned()
                                        || (between.a - 1.0).abs() > 1e-3
                                        || (between.d - 1.0).abs() > 1e-3
                                    {
                                        return None;
                                    }
                                    Point::new(between.e, between.f)
                                }
                                _ => Point::ZERO,
                            };
                            Some(sticky_shift(layer.bounds.translate(delta), sticky, s_layer, at))
                        })
                        .unwrap_or(Point::ZERO);
                    Point::new(layer.bounds.x + shift.x, layer.bounds.y + shift.y)
                }
                _ => Point::new(layer.bounds.x, layer.bounds.y),
            };
            let fixed = matches!(layer.position, Position::Fixed);
            let parent_space = match (parent, fixed) {
                (Some(p), false) => geometry.content_world[p],
                _ => Transform::IDENTITY,
            };
            let parent_snappable = match (parent, fixed) {
                (Some(p), false) => snappable[p],
                _ => true,
            };
            let can_snap = parent_snappable && anim.transform.is_none();
            snappable.push(can_snap);
            let raw_parent = match (parent, fixed) {
                (Some(p), false) => raw_content[p],
                _ => Transform::IDENTITY,
            };
            let raw_world = raw_parent.after(&Transform::translation(offset.x, offset.y)).after(&local);
            let mut world = parent_space.after(&Transform::translation(offset.x, offset.y)).after(&local);
            if can_snap {
                world = snap_translation(world, device_scale);
            }
            let scroll_at = layer.scroll.as_ref().map(|_| (dynamic.scroll)(layer.id).unwrap_or(Point::ZERO));
            let mut content_world = match scroll_at {
                Some(at) => {
                    let stretch = (dynamic.overscroll)(layer.id);
                    world.after(&Transform::translation(-(at.x + stretch.x), -(at.y + stretch.y)))
                }
                None => world,
            };
            raw_content.push(match scroll_at {
                Some(at) => {
                    let stretch = (dynamic.overscroll)(layer.id);
                    raw_world.after(&Transform::translation(-(at.x + stretch.x), -(at.y + stretch.y)))
                }
                None => raw_world,
            });
            if can_snap {
                // Same rounding for every frame, so text and borders never
                // shimmer between two fractional positions while scrolling.
                content_world = snap_translation(content_world, device_scale);
            }
            let mut clip = match (parent, fixed) {
                (Some(p), false) => geometry.clip[p],
                _ => None,
            };
            let mut hidden = match (parent, fixed) {
                (Some(p), false) => geometry.hidden[p],
                _ => false,
            };
            if layer.clips_children || layer.scroll.is_some() {
                let own = world.map_rect(Rect::new(0.0, 0.0, layer.bounds.width, layer.bounds.height));
                clip = match clip {
                    Some(existing) => existing.intersect(own),
                    None => Some(own),
                };
                if clip.is_none() {
                    hidden = true;
                    clip = Some(Rect::default());
                }
            }
            let own_opacity = anim.opacity.unwrap_or(layer.opacity).clamp(0.0, 1.0);
            let inherited = match (parent, fixed) {
                (Some(p), false) => geometry.opacity[p],
                _ => 1.0,
            };
            let opacity = inherited * own_opacity;
            if opacity <= 0.0 || !world.is_finite() {
                hidden = true;
            }
            let static_scale = {
                let m = &layer.transform;
                (m.determinant().abs()).sqrt().max(1e-3)
            };
            let own_scale = (dynamic.animation_max_scale)(layer.id).unwrap_or(static_scale);
            let inherited_scale = match (parent, fixed) {
                (Some(p), false) => geometry.raster_scale[p],
                _ => 1.0,
            };
            geometry.world.push(world);
            geometry.content_world.push(content_world);
            geometry.clip.push(clip);
            geometry.hidden.push(hidden);
            geometry.opacity.push(opacity);
            geometry.raster_scale.push((inherited_scale * own_scale).clamp(0.05, 16.0));
            scroller.push(nearest_scroller);
        }
        geometry
    }

    /// Topmost hit-testable layer under a viewport point.
    pub fn hit_test(&self, tree: &LayerTree, point: Point) -> Option<usize> {
        for i in (0..tree.layers.len()).rev() {
            let layer = &tree.layers[i];
            if self.hidden[i] || !layer.hit_testable {
                continue;
            }
            if let Some(clip) = self.clip[i]
                && !clip.contains(point)
            {
                continue;
            }
            let Some(inverse) = self.world[i].invert() else { continue };
            let local = inverse.map_point(point);
            if Rect::new(0.0, 0.0, layer.bounds.width, layer.bounds.height).contains(local) {
                return Some(i);
            }
        }
        None
    }

    /// The layer and its ancestors, innermost first. A fixed layer continues at the root.
    pub fn ancestry(&self, tree: &LayerTree, start: usize) -> Vec<usize> {
        let mut chain = vec![start];
        let mut current = start;
        while let Some(parent) = if matches!(tree.layers[current].position, Position::Fixed) {
            (current != 0).then_some(0)
        } else {
            self.parent[current]
        } {
            chain.push(parent);
            current = parent;
            if chain.len() > tree.layers.len() {
                break;
            }
        }
        chain
    }

    /// Point in the layer's content space (scroll space for scrollers).
    pub fn to_content(&self, i: usize, point: Point) -> Option<Point> {
        self.content_world[i].invert().map(|inverse| inverse.map_point(point))
    }
}

/// Rounds the translation of a transform that only moves content to whole
/// device pixels. Scaled, rotated or skewed transforms are returned as they are.
fn snap_translation(t: Transform, device_scale: f32) -> Transform {
    const TOLERANCE: f32 = 1e-5;
    let plain = (t.a - 1.0).abs() < TOLERANCE && (t.d - 1.0).abs() < TOLERANCE && t.b.abs() < TOLERANCE && t.c.abs() < TOLERANCE;
    if !plain || !t.is_finite() {
        return t;
    }
    let round = |v: f32| (v * device_scale).round() / device_scale;
    Transform { e: round(t.e), f: round(t.f), ..t }
}

/// `r`: the sticky box's layer bounds in the scroller's content space.
fn sticky_shift(r: Rect, sticky: &crate::layer::Sticky, scroller: &Layer, at: Point) -> Point {
    let Some(props) = &scroller.scroll else { return Point::ZERO };
    let (port_w, port_h) = (scroller.bounds.width, scroller.bounds.height);
    let mut dx = 0.0;
    let mut dy = 0.0;
    if let Some(top) = sticky.top {
        let min = at.y + top;
        if r.y < min {
            dy = min - r.y;
        }
    }
    if dy == 0.0
        && let Some(bottom) = sticky.bottom
    {
        let max = at.y + port_h - bottom;
        if r.bottom() > max {
            dy = max - r.bottom();
        }
    }
    if let Some(left) = sticky.left {
        let min = at.x + left;
        if r.x < min {
            dx = min - r.x;
        }
    }
    if dx == 0.0
        && let Some(right) = sticky.right
    {
        let max = at.x + port_w - right;
        if r.right() > max {
            dx = max - r.right();
        }
    }
    // The element never leaves its containing block.
    let c = sticky.container;
    if !c.is_empty() {
        if dy != 0.0 {
            let (lo, hi) = (c.y - r.y, c.bottom() - r.bottom());
            if lo <= hi {
                dy = dy.clamp(lo, hi);
            }
        }
        if dx != 0.0 {
            let (lo, hi) = (c.x - r.x, c.right() - r.right());
            if lo <= hi {
                dx = dx.clamp(lo, hi);
            }
        }
    }
    let _ = props;
    Point::new(dx, dy)
}

#[derive(Clone)]
pub enum QuadSource {
    Solid(Color),
    /// The layer background where no raster is ready (checkerboard).
    Checker(Color),
    Tile { buffer: Arc<TileBuffer>, src: Rect },
    /// A GPU surface owned elsewhere.
    External(u64),
}

#[derive(Clone)]
pub struct Quad {
    /// In the layer's content space; `transform` maps it to the viewport.
    pub rect: Rect,
    pub transform: Transform,
    /// Viewport-space clip, `None` for the whole viewport.
    pub clip: Option<Rect>,
    pub opacity: f32,
    pub source: QuadSource,
    pub layer: LayerId,
}

/// A scrollbar thumb or track the window may hit-test without asking the
/// compositor thread, so ordinary pointer events keep going straight to the page.
#[derive(Clone, Copy, Debug)]
pub struct ScrollbarHit {
    pub layer: LayerId,
    pub axis: Axis,
    pub track: Rect,
    pub thumb: Rect,
}

/// One frame for the window, immutable once published.
pub struct Frame {
    pub sequence: u64,
    pub document: u64,
    pub epoch: u64,
    pub viewport: crate::geometry::Size,
    pub device_scale: f32,
    pub background: Color,
    pub quads: Vec<Quad>,
    pub scrollbars: Vec<ScrollbarHit>,
    /// Some visible area had no raster, only the background.
    pub checkerboard: bool,
    /// Root scroller offset, for the page-facing UI (find bar, zoom indicator).
    pub root_scroll: Point,
    /// Whether keyboard scrolling may go to the compositor.
    pub keyboard_scroll: bool,
    /// The frame was built for a different viewport size than the window now has.
    pub viewport_pending: bool,
}

pub struct BuildParams<'a> {
    pub sequence: u64,
    pub viewport: crate::geometry::Size,
    pub scroll_velocity: &'a dyn Fn(LayerId) -> Point,
    pub fast_scroll_speed: f32,
    /// Opacity of a scroller's overlay scrollbars (they fade out when idle).
    pub scrollbar_alpha: &'a dyn Fn(LayerId) -> f32,
    /// The raster can draw at any scale. When false, tiles are drawn at the
    /// device scale only and the layer's own scale is applied when drawing.
    pub arbitrary_scale: bool,
}

pub fn build_frame(
    tree: &LayerTree,
    geometry: &Geometry,
    scroll: &dyn Fn(LayerId) -> Option<Point>,
    tiles: &mut TileManager,
    params: &BuildParams<'_>,
) -> Frame {
    let viewport_rect = Rect::from_size(params.viewport);
    let mut quads = Vec::new();
    let mut hits = Vec::new();
    let mut checkerboard = false;
    let mut stack: Vec<usize> = Vec::new();
    tiles.begin_frame();
    let finish = |i: usize, quads: &mut Vec<Quad>, hits: &mut Vec<ScrollbarHit>| {
        emit_scrollbars(tree, geometry, scroll, params.scrollbar_alpha, i, quads, hits);
    };
    for (i, layer) in tree.layers.iter().enumerate() {
        while let Some(&top) = stack.last() {
            if Some(top) == geometry.parent[i] {
                break;
            }
            stack.pop();
            finish(top, &mut quads, &mut hits);
        }
        stack.push(i);
        if geometry.hidden[i] {
            continue;
        }
        let clip = geometry.clip[i];
        let visible_viewport = match clip {
            Some(clip) => clip.intersect(viewport_rect),
            None => Some(viewport_rect),
        };
        let Some(visible_viewport) = visible_viewport else { continue };
        let content_world = geometry.content_world[i];
        let opacity = geometry.opacity[i];
        let area = Rect::new(0.0, 0.0, layer.content_size.width, layer.content_size.height);
        match &layer.content {
            Content::None => {}
            Content::Solid(color) => quads.push(Quad {
                rect: area,
                transform: content_world,
                clip,
                opacity,
                source: QuadSource::Solid(*color),
                layer: layer.id,
            }),
            Content::External(slot) => quads.push(Quad {
                rect: area,
                transform: content_world,
                clip,
                opacity,
                source: QuadSource::External(*slot),
                layer: layer.id,
            }),
            Content::Display { .. } => {
                let Some(inverse) = content_world.invert() else { continue };
                let Some(visible) = inverse.map_rect(visible_viewport).intersect(area) else {
                    continue;
                };
                let velocity = (params.scroll_velocity)(layer.id);
                let speed = (velocity.x * velocity.x + velocity.y * velocity.y).sqrt();
                let fast = speed > params.fast_scroll_speed;
                let raster = if params.arbitrary_scale {
                    geometry.raster_scale[i] * tree.device_scale
                } else {
                    tree.device_scale
                };
                let mut draws = Vec::new();
                if tiles.layer_draws(layer, visible, raster, fast, velocity, &mut draws) {
                    checkerboard = true;
                }
                for draw in draws {
                    match draw {
                        TileDraw::Checker { rect } => {
                            if layer.background.0 >> 24 != 0 {
                                quads.push(Quad {
                                    rect,
                                    transform: content_world,
                                    clip,
                                    opacity,
                                    source: QuadSource::Checker(layer.background),
                                    layer: layer.id,
                                });
                            }
                        }
                        TileDraw::Tile { rect, buffer, src } => quads.push(Quad {
                            rect,
                            transform: content_world,
                            clip,
                            opacity,
                            source: QuadSource::Tile { buffer, src },
                            layer: layer.id,
                        }),
                    }
                }
            }
        }
    }
    while let Some(top) = stack.pop() {
        finish(top, &mut quads, &mut hits);
    }
    let root_scroll = tree
        .layers
        .iter()
        .find(|l| l.scroll.is_some())
        .and_then(|l| scroll(l.id))
        .unwrap_or(Point::ZERO);
    Frame {
        sequence: params.sequence,
        document: tree.document,
        epoch: tree.epoch,
        viewport: tree.viewport,
        device_scale: tree.device_scale,
        background: tree.background,
        quads,
        scrollbars: hits,
        checkerboard,
        root_scroll,
        keyboard_scroll: tree.keyboard_scroll,
        viewport_pending: tree.viewport != params.viewport,
    }
}

fn emit_scrollbars(
    tree: &LayerTree,
    geometry: &Geometry,
    scroll: &dyn Fn(LayerId) -> Option<Point>,
    alpha: &dyn Fn(LayerId) -> f32,
    i: usize,
    quads: &mut Vec<Quad>,
    hits: &mut Vec<ScrollbarHit>,
) {
    let layer = &tree.layers[i];
    let (Some(bars), Some(props)) = (&layer.scrollbars, &layer.scroll) else { return };
    if geometry.hidden[i] {
        return;
    }
    let at = scroll(layer.id).unwrap_or(Point::ZERO);
    let fade = alpha(layer.id);
    for (axis, track, thumb) in scrollbar_rects(layer, props, bars, at) {
        let world = geometry.world[i];
        let clip = geometry.clip[i];
        let opacity = geometry.opacity[i] * fade;
        // Hidden bars still take pointer input: hovering shows them again.
        if opacity <= 0.0 {
            if world.is_axis_aligned() {
                hits.push(ScrollbarHit { layer: layer.id, axis, track: world.map_rect(track), thumb: world.map_rect(thumb) });
            }
            continue;
        }
        if bars.track.0 >> 24 != 0 {
            quads.push(Quad {
                rect: track,
                transform: world,
                clip,
                opacity,
                source: QuadSource::Solid(bars.track),
                layer: layer.id,
            });
        }
        quads.push(Quad {
            rect: thumb,
            transform: world,
            clip,
            opacity,
            source: QuadSource::Solid(bars.thumb),
            layer: layer.id,
        });
        if world.is_axis_aligned() {
            hits.push(ScrollbarHit {
                layer: layer.id,
                axis,
                track: world.map_rect(track),
                thumb: world.map_rect(thumb),
            });
        }
    }
}
