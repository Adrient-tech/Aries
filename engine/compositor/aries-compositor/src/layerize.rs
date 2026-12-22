//! Layerization: which boxes of the page get their own compositor layer, and
//! when a new commit is needed.
//!
//! The page side walks its box tree once per paint and describes every box as
//! a [`Candidate`] (parents before children). The [`Layerizer`] keeps the
//! boxes that need a layer (scroll containers, fixed and sticky boxes, boxes
//! with a running transform or opacity animation or `will-change`), folds the
//! others into the nearest layer above them, numbers content versions, turns
//! page-made scrolls into scroll requests, and returns a tree only when
//! something the compositor draws or decides with has changed.

use std::collections::HashMap;

use crate::geometry::{Point, Rect, Size, Transform};
use crate::layer::{
    Color, Content, Layer, LayerId, LayerTree, Position, ScrollProps, ScrollRequest, Scrollbars,
};

/// One box of the page, described by the page side.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// Stable for the life of the box (a node identity, not an index).
    pub id: u64,
    /// The candidate it sits in; `None` only for the first (the root).
    pub parent: Option<u64>,
    /// Position of the box origin in the parent candidate's content space
    /// (unscrolled). For a fixed box: in viewport coordinates.
    pub offset: Point,
    pub size: Size,
    /// Size of the scrollable content (scroll containers) else the box size.
    pub content_size: Size,
    pub transform: Transform,
    pub transform_origin: Point,
    pub opacity: f32,
    pub position: Position,
    pub scroll: Option<ScrollProps>,
    pub scrollbars: Option<Scrollbars>,
    pub clips: bool,
    pub will_change: bool,
    /// A transform or opacity animation runs or is about to start on this box.
    pub animating: bool,
    /// Hash of everything painted for this box and the descendants folded into it.
    pub paint_hash: u64,
    /// Damage since the previous paint in the layer's content space, when the
    /// painter knows it. `None` = unknown (everything).
    pub damage: Option<Vec<Rect>>,
    pub blocking_wheel: Vec<Rect>,
    pub background: Color,
    pub hit_testable: bool,
    /// Perspective, 3D transforms, filters, blend modes or masks on the box:
    /// its pixels depend on the content below, so it cannot be a flat layer.
    pub needs_main_thread_paint: bool,
    /// Some ancestor between this box and its layer has a transform: offsets
    /// cannot be added up, so the box stays folded into that ancestor.
    pub under_transform: bool,
    /// A GPU surface (canvas, video) slot this box shows.
    pub external: Option<u64>,
}

impl Candidate {
    pub fn new(id: u64, parent: Option<u64>, offset: Point, size: Size) -> Self {
        Self {
            id,
            parent,
            offset,
            size,
            content_size: size,
            transform: Transform::IDENTITY,
            transform_origin: Point::new(size.width / 2.0, size.height / 2.0),
            opacity: 1.0,
            position: Position::Normal,
            scroll: None,
            scrollbars: None,
            clips: false,
            will_change: false,
            animating: false,
            paint_hash: 0,
            damage: None,
            blocking_wheel: Vec::new(),
            background: Color::TRANSPARENT,
            hit_testable: true,
            needs_main_thread_paint: false,
            under_transform: false,
            external: None,
        }
    }

    /// Whether this box gets its own layer.
    pub fn wants_layer(&self, is_root: bool) -> bool {
        if is_root {
            return true;
        }
        if self.needs_main_thread_paint || self.under_transform {
            return false;
        }
        self.scroll.is_some()
            || self.external.is_some()
            || !matches!(self.position, Position::Normal)
            || self.animating
            || self.will_change
    }
}

/// Inputs that are not per box.
#[derive(Clone, Debug)]
pub struct PageFacts {
    pub document: u64,
    pub viewport: Size,
    pub device_scale: f32,
    pub background: Color,
    pub keyboard_target: Option<u64>,
    pub keyboard_scroll: bool,
    pub scroll_locked: bool,
}

#[derive(Default)]
pub struct Layerizer {
    epoch: u64,
    last: Option<LayerTree>,
    versions: HashMap<u64, (u64, u64)>,
    requests: HashMap<u64, ScrollRequest>,
    next_request: u64,
    document: u64,
}

impl Layerizer {
    /// The page itself scrolled a box (`scrollTo`, a focus or anchor jump).
    /// The request reaches the compositor with the next commit. Returns its id.
    pub fn request_scroll(&mut self, id: u64, offset: Point, smooth: bool) -> u64 {
        self.next_request += 1;
        let request = ScrollRequest { id: self.next_request, offset, smooth };
        self.requests.insert(id, request);
        request.id
    }

    /// Builds the layer tree for these boxes. `None` when nothing changed that
    /// the compositor would draw or decide with, so no commit is needed.
    pub fn build(&mut self, facts: &PageFacts, candidates: &[Candidate]) -> Option<LayerTree> {
        if candidates.is_empty() {
            return None;
        }
        if facts.document != self.document {
            *self = Self { document: facts.document, ..Self::default() };
        }
        let index: HashMap<u64, usize> = candidates.iter().enumerate().map(|(i, c)| (c.id, i)).collect();
        let mut layered: Vec<bool> = Vec::with_capacity(candidates.len());
        // Nearest layer above (or at) each candidate and the origin of the
        // candidate in that layer's content space.
        let mut layer_of: Vec<usize> = Vec::with_capacity(candidates.len());
        let mut origin: Vec<Point> = Vec::with_capacity(candidates.len());
        let mut layers: Vec<Layer> = Vec::new();
        for (i, c) in candidates.iter().enumerate() {
            let parent = c.parent.and_then(|id| index.get(&id).copied()).filter(|p| *p < i);
            let is_root = i == 0;
            let wants = c.wants_layer(is_root);
            layered.push(wants);
            let (parent_layer, parent_origin) = match parent {
                Some(p) => (layer_of[p], origin[p]),
                None => (0, Point::ZERO),
            };
            if !wants {
                layer_of.push(parent_layer);
                // A folded box sits at its offset inside the parent's content space.
                origin.push(match parent {
                    Some(p) if layered[p] => c.offset,
                    Some(_) => parent_origin.add(c.offset),
                    None => c.offset,
                });
                continue;
            }
            let parent_id = parent.map(|p| LayerId(candidates[layer_of[p]].id));
            let offset = match (parent, &c.position) {
                (_, Position::Fixed) => c.offset,
                (Some(p), _) if layered[p] => c.offset,
                (Some(_), _) => parent_origin.add(c.offset),
                (None, _) => c.offset,
            };
            let mut layer = Layer::new(LayerId(c.id), parent_id, Rect::new(offset.x, offset.y, c.size.width, c.size.height));
            layer.content_size = c.content_size;
            layer.transform = c.transform;
            layer.transform_origin = c.transform_origin;
            layer.opacity = c.opacity;
            layer.position = c.position.clone();
            layer.clips_children = c.clips || c.scroll.is_some();
            layer.background = c.background;
            layer.scroll = c.scroll.clone().map(|mut props| {
                if let Some(request) = self.requests.get(&c.id) {
                    props.request = Some(*request);
                }
                props
            });
            layer.scrollbars = c.scrollbars.clone();
            layer.blocking_wheel = c.blocking_wheel.clone();
            layer.hit_testable = c.hit_testable;
            layer.will_change = c.will_change || c.animating;
            layer.content = if let Some(slot) = c.external {
                Content::External(slot)
            } else if c.paint_hash == 0 {
                Content::None
            } else {
                let entry = self.versions.entry(c.id).or_insert((c.paint_hash, 1));
                let mut invalidation = None;
                if entry.0 != c.paint_hash {
                    entry.0 = c.paint_hash;
                    entry.1 += 1;
                    invalidation = c.damage.clone();
                }
                Content::Display { version: entry.1, invalidation }
            };
            layers.push(layer);
            layer_of.push(i);
            origin.push(Point::ZERO);
        }
        self.versions.retain(|id, _| layers.iter().any(|l| l.id.0 == *id));
        self.requests.retain(|id, _| layers.iter().any(|l| l.id.0 == *id && l.scroll.is_some()));
        let tree = LayerTree {
            epoch: self.epoch + 1,
            document: facts.document,
            viewport: facts.viewport,
            device_scale: facts.device_scale,
            background: facts.background,
            keyboard_target: facts.keyboard_target.map(LayerId),
            keyboard_scroll: facts.keyboard_scroll,
            scroll_locked: facts.scroll_locked,
            layers,
        };
        if let Some(last) = &self.last
            && same_for_compositor(last, &tree)
        {
            return None;
        }
        self.epoch = tree.epoch;
        // Requests are delivered once: the compositor remembers the applied id.
        self.requests.clear();
        self.last = Some(tree.clone());
        Some(tree)
    }
}

/// Equal except for the epoch and the page's own scroll offsets, which follow
/// the compositor's and must not cause a commit by themselves.
fn same_for_compositor(a: &LayerTree, b: &LayerTree) -> bool {
    if a.document != b.document
        || a.viewport != b.viewport
        || a.device_scale != b.device_scale
        || a.background != b.background
        || a.keyboard_target != b.keyboard_target
        || a.keyboard_scroll != b.keyboard_scroll
        || a.layers.len() != b.layers.len()
    {
        return false;
    }
    a.layers.iter().zip(&b.layers).all(|(x, y)| {
        let mut x = x.clone();
        let mut y = y.clone();
        for layer in [&mut x, &mut y] {
            if let Some(scroll) = &mut layer.scroll {
                scroll.offset = Point::ZERO;
            }
        }
        x == y
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> PageFacts {
        PageFacts {
            document: 1,
            viewport: Size::new(800.0, 600.0),
            device_scale: 1.0,
            background: Color::WHITE,
            keyboard_target: None,
            keyboard_scroll: true,
            scroll_locked: false,
        }
    }

    fn root() -> Candidate {
        let mut c = Candidate::new(1, None, Point::ZERO, Size::new(800.0, 600.0));
        c.content_size = Size::new(800.0, 3000.0);
        c.paint_hash = 10;
        c.scroll = Some(ScrollProps {
            offset: Point::ZERO,
            min: Point::ZERO,
            max: Point::new(0.0, 2400.0),
            allow_x: false,
            allow_y: true,
            chain_x: true,
            chain_y: true,
            smooth: false,
            main_thread: crate::layer::MainThreadReasons::NONE,
            request: None,
            snap: None,
            anchor: None,
        });
        c
    }

    #[test]
    fn plain_boxes_fold_into_the_layer_above_and_special_ones_get_layers() {
        let plain = Candidate::new(2, Some(1), Point::new(0.0, 50.0), Size::new(100.0, 100.0));
        let mut animated = Candidate::new(3, Some(2), Point::new(10.0, 10.0), Size::new(40.0, 40.0));
        animated.animating = true;
        animated.paint_hash = 7;
        let mut fixed = Candidate::new(4, Some(1), Point::new(700.0, 0.0), Size::new(100.0, 50.0));
        fixed.position = Position::Fixed;
        let mut layerizer = Layerizer::default();
        let tree = layerizer.build(&facts(), &[root(), plain, animated, fixed]).unwrap();
        let ids: Vec<u64> = tree.layers.iter().map(|l| l.id.0).collect();
        assert_eq!(ids, vec![1, 3, 4]);
        // The animated box is inside the folded box 2 (at y 50): its offset adds up.
        assert_eq!(tree.layers[1].bounds, Rect::new(10.0, 60.0, 40.0, 40.0));
        assert_eq!(tree.layers[1].parent, Some(LayerId(1)));
        assert!(tree.layers[1].will_change);
        assert!(tree.validate().is_ok());
    }

    #[test]
    fn boxes_that_depend_on_what_is_below_stay_folded() {
        let mut filtered = Candidate::new(2, Some(1), Point::ZERO, Size::new(10.0, 10.0));
        filtered.animating = true;
        filtered.needs_main_thread_paint = true;
        let tree = Layerizer::default().build(&facts(), &[root(), filtered]).unwrap();
        assert_eq!(tree.layers.len(), 1);
    }

    #[test]
    fn no_commit_when_only_the_page_offset_follows_the_compositor() {
        let mut layerizer = Layerizer::default();
        assert!(layerizer.build(&facts(), &[root()]).is_some());
        let mut moved = root();
        moved.scroll.as_mut().unwrap().offset = Point::new(0.0, 400.0);
        assert!(layerizer.build(&facts(), &[moved]).is_none());
        let mut painted = root();
        painted.paint_hash = 11;
        let tree = layerizer.build(&facts(), &[painted]).unwrap();
        assert_eq!(tree.layers[0].content.version(), 2);
        assert_eq!(tree.epoch, 2);
    }

    #[test]
    fn page_scroll_requests_ride_the_next_commit_once() {
        let mut layerizer = Layerizer::default();
        layerizer.build(&facts(), &[root()]);
        let id = layerizer.request_scroll(1, Point::new(0.0, 900.0), true);
        let mut painted = root();
        painted.paint_hash = 12;
        let tree = layerizer.build(&facts(), &[painted.clone()]).unwrap();
        let request = tree.layers[0].scroll.as_ref().unwrap().request.unwrap();
        assert_eq!((request.id, request.offset.y, request.smooth), (id, 900.0, true));
        painted.paint_hash = 13;
        let next = layerizer.build(&facts(), &[painted]).unwrap();
        assert!(next.layers[0].scroll.as_ref().unwrap().request.is_none());
    }
}
