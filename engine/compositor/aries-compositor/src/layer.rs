//! The layer tree the renderer commits to the compositor.
//!
//! Layers are listed in paint order, parents before children (a pre-order walk
//! of the tree, siblings back to front). A layer's `bounds` are in the content
//! space of its parent. A scroll container's own content and its children live
//! in its scroll space, which is moved by the scroll offset and clipped to the
//! container's box.

use aries_ipc::{DecodeError, Decoder, Encoder, Wire};

use crate::geometry::{Point, Rect, Size, Transform, read_f32, wire_f32};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(pub u64);

/// Straight-alpha colour, `0xAARRGGBB`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color(pub u32);

impl Color {
    pub const WHITE: Self = Self(0xffff_ffff);
    pub const TRANSPARENT: Self = Self(0);
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sticky {
    pub top: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub left: Option<f32>,
    /// The containing block the element may not leave, in the parent's content space.
    pub container: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Position {
    Normal,
    /// Positioned against the viewport: ignores scrolling and transforms of its ancestors.
    Fixed,
    Sticky(Sticky),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    None,
    /// Rastered on demand through the `TileRaster` interface. `invalidation`
    /// lists the content-space rectangles that changed since the previous
    /// version; `None` means everything changed.
    Display { version: u64, invalidation: Option<Vec<Rect>> },
    Solid(Color),
    /// A GPU surface owned elsewhere (canvas, video), identified by its slot id.
    External(u64),
}

impl Content {
    pub fn version(&self) -> u64 {
        match self {
            Self::Display { version, .. } => *version,
            _ => 0,
        }
    }
}

/// Why a scroller cannot be driven by the compositor alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MainThreadReasons(pub u8);

impl MainThreadReasons {
    pub const NONE: Self = Self(0);
    /// The scroller uses scroll-snap: snap points are chosen by the page.
    pub const SCROLL_SNAP: Self = Self(1);
    /// The page asked to be the only scroller (for example a pending programmatic smooth scroll).
    pub const PAGE_OWNED: Self = Self(2);

    pub fn any(self) -> bool {
        self.0 != 0
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScrollProps {
    /// The page's offset at commit time. The compositor keeps its own offset
    /// unless `request` is newer than the last request it applied.
    pub offset: Point,
    pub min: Point,
    pub max: Point,
    pub allow_x: bool,
    pub allow_y: bool,
    /// Whether leftover scroll passes to the ancestor scroller (overscroll-behavior).
    pub chain_x: bool,
    pub chain_y: bool,
    /// `scroll-behavior: smooth` (applies to programmatic and keyboard scrolls).
    pub smooth: bool,
    pub main_thread: MainThreadReasons,
    /// A scroll the page itself made (`scrollTo`, anchor, focus). Applied once per id.
    pub request: Option<ScrollRequest>,
    /// Snap positions (`scroll-snap-type`), applied after a gesture ends.
    pub snap: Option<crate::snap::SnapPoints>,
    /// A box the page keeps in view (scroll anchoring). When the same box
    /// sits higher or lower in the next commit, the compositor moves its own
    /// offset by the difference, so content that changed size above the
    /// viewport does not jump while a wheel, touch or fling scroll runs here.
    pub anchor: Option<ScrollAnchorHint>,
}

/// Where the anchor box's top edge is in the scroller's content space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollAnchorHint {
    pub key: u64,
    pub top: f32,
}

impl Wire for ScrollAnchorHint {
    fn encode(&self, out: &mut Encoder) {
        out.u64(self.key);
        wire_f32(out, self.top);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self { key: input.u64()?, top: read_f32(input)? })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollRequest {
    pub id: u64,
    pub offset: Point,
    pub smooth: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scrollbars {
    pub vertical: bool,
    pub horizontal: bool,
    pub thickness: f32,
    pub min_thumb: f32,
    pub thumb: Color,
    pub track: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub id: LayerId,
    pub parent: Option<LayerId>,
    pub bounds: Rect,
    /// Size of the scroll space (scroll containers) or of the layer content.
    pub content_size: Size,
    pub transform: Transform,
    /// Point the transform is applied around, relative to the bounds origin.
    pub transform_origin: Point,
    pub opacity: f32,
    pub position: Position,
    /// Children and content are clipped to `bounds` (always true for scrollers).
    pub clips_children: bool,
    pub content: Content,
    /// Colour shown while a tile is not rastered yet.
    pub background: Color,
    pub scroll: Option<ScrollProps>,
    pub scrollbars: Option<Scrollbars>,
    /// Regions (content space) where a non-passive wheel listener forces main-thread scrolling.
    pub blocking_wheel: Vec<Rect>,
    /// Takes part in input hit testing.
    pub hit_testable: bool,
    /// The page declared `will-change: transform | opacity`: keep raster ready for animation.
    pub will_change: bool,
}

impl Layer {
    pub fn new(id: LayerId, parent: Option<LayerId>, bounds: Rect) -> Self {
        Self {
            id,
            parent,
            bounds,
            content_size: Size::new(bounds.width, bounds.height),
            transform: Transform::IDENTITY,
            transform_origin: Point::new(bounds.width / 2.0, bounds.height / 2.0),
            opacity: 1.0,
            position: Position::Normal,
            clips_children: false,
            content: Content::None,
            background: Color::TRANSPARENT,
            scroll: None,
            scrollbars: None,
            blocking_wheel: Vec::new(),
            hit_testable: true,
            will_change: false,
        }
    }

    /// The layer's transform applied around its origin, in the layer's local space.
    pub fn local_transform(&self, transform: &Transform) -> Transform {
        Transform::translation(self.transform_origin.x, self.transform_origin.y)
            .after(transform)
            .after(&Transform::translation(-self.transform_origin.x, -self.transform_origin.y))
    }
}

/// One commit from the renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerTree {
    /// Increases with every commit of one renderer.
    pub epoch: u64,
    /// Identifies the document; a new document drops all compositor state.
    pub document: u64,
    pub viewport: Size,
    pub device_scale: f32,
    pub background: Color,
    /// The scroller keyboard scrolling targets (the focused scroller, else the root scroller).
    pub keyboard_target: Option<LayerId>,
    /// Keyboard scrolling may run on the compositor: no text control is focused
    /// and no key listener can cancel the scroll.
    pub keyboard_scroll: bool,
    /// Body/background scroll is locked: a modal `<dialog>`, a `body`/`html`
    /// with `overflow: hidden`, or a fixed/absolute top-layer element that
    /// absorbs pointer events is present. While true, wheel and touch scroll
    /// events are forwarded to the page rather than applied by the compositor,
    /// so the background page does not scroll behind an open popup or overlay.
    pub scroll_locked: bool,
    pub layers: Vec<Layer>,
}

/// Most layers a renderer may commit. A larger tree is rejected.
pub const MAX_LAYERS: usize = 4096;
const MAX_RECTS: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub enum TreeError {
    TooManyLayers,
    Empty,
    ParentMissing(LayerId),
    DuplicateId(LayerId),
    NotFinite,
}

impl LayerTree {
    /// Checks the invariants the compositor relies on. A renderer is untrusted.
    pub fn validate(&self) -> Result<(), TreeError> {
        if self.layers.is_empty() {
            return Err(TreeError::Empty);
        }
        if self.layers.len() > MAX_LAYERS {
            return Err(TreeError::TooManyLayers);
        }
        if !(self.device_scale.is_finite() && self.device_scale > 0.0 && self.device_scale <= 16.0) {
            return Err(TreeError::NotFinite);
        }
        let mut seen = std::collections::HashSet::with_capacity(self.layers.len());
        for layer in &self.layers {
            if !seen.insert(layer.id) {
                return Err(TreeError::DuplicateId(layer.id));
            }
            // Parents come first, so a parent not seen yet is a forward or missing reference.
            if let Some(parent) = layer.parent
                && !seen.contains(&parent)
            {
                return Err(TreeError::ParentMissing(parent));
            }
            if !layer.transform.is_finite()
                || !layer.opacity.is_finite()
                || ![layer.bounds.x, layer.bounds.y, layer.bounds.width, layer.bounds.height]
                    .iter()
                    .all(|v| v.is_finite())
                || !(layer.content_size.width.is_finite() && layer.content_size.height.is_finite())
            {
                return Err(TreeError::NotFinite);
            }
        }
        Ok(())
    }

    pub fn layer(&self, id: LayerId) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }

    pub fn root(&self) -> Option<&Layer> {
        self.layers.first()
    }
}

// ---- wire ----

fn put_opt_f32(out: &mut Encoder, v: Option<f32>) {
    match v {
        None => {
            out.u8(0);
        }
        Some(v) => {
            out.u8(1);
            wire_f32(out, v);
        }
    }
}

fn get_opt_f32(input: &mut Decoder<'_>) -> Result<Option<f32>, DecodeError> {
    match input.u8()? {
        0 => Ok(None),
        1 => Ok(Some(read_f32(input)?)),
        other => Err(DecodeError::BadTag(other)),
    }
}

impl Wire for LayerId {
    fn encode(&self, out: &mut Encoder) {
        out.u64(self.0);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self(input.u64()?))
    }
}

impl Wire for Color {
    fn encode(&self, out: &mut Encoder) {
        out.u32(self.0);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self(input.u32()?))
    }
}

impl Wire for Position {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::Normal => {
                out.u8(0);
            }
            Self::Fixed => {
                out.u8(1);
            }
            Self::Sticky(s) => {
                out.u8(2);
                put_opt_f32(out, s.top);
                put_opt_f32(out, s.right);
                put_opt_f32(out, s.bottom);
                put_opt_f32(out, s.left);
                s.container.encode(out);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::Normal,
            1 => Self::Fixed,
            2 => Self::Sticky(Sticky {
                top: get_opt_f32(input)?,
                right: get_opt_f32(input)?,
                bottom: get_opt_f32(input)?,
                left: get_opt_f32(input)?,
                container: Rect::decode(input)?,
            }),
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

impl Wire for Content {
    fn encode(&self, out: &mut Encoder) {
        match self {
            Self::None => {
                out.u8(0);
            }
            Self::Display { version, invalidation } => {
                out.u8(1).u64(*version);
                match invalidation {
                    None => {
                        out.u8(0);
                    }
                    Some(rects) => {
                        out.u8(1);
                        rects.encode(out);
                    }
                }
            }
            Self::Solid(color) => {
                out.u8(2);
                color.encode(out);
            }
            Self::External(slot) => {
                out.u8(3).u64(*slot);
            }
        }
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(match input.u8()? {
            0 => Self::None,
            1 => {
                let version = input.u64()?;
                let invalidation = match input.u8()? {
                    0 => None,
                    1 => {
                        let rects = Vec::<Rect>::decode(input)?;
                        if rects.len() > MAX_RECTS {
                            return Err(DecodeError::TooLong);
                        }
                        Some(rects)
                    }
                    other => return Err(DecodeError::BadTag(other)),
                };
                Self::Display { version, invalidation }
            }
            2 => Self::Solid(Color::decode(input)?),
            3 => Self::External(input.u64()?),
            other => return Err(DecodeError::BadTag(other)),
        })
    }
}

impl Wire for ScrollRequest {
    fn encode(&self, out: &mut Encoder) {
        out.u64(self.id);
        self.offset.encode(out);
        out.bool(self.smooth);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self { id: input.u64()?, offset: Point::decode(input)?, smooth: input.bool()? })
    }
}

impl Wire for ScrollProps {
    fn encode(&self, out: &mut Encoder) {
        self.offset.encode(out);
        self.min.encode(out);
        self.max.encode(out);
        out.bool(self.allow_x).bool(self.allow_y).bool(self.chain_x).bool(self.chain_y).bool(self.smooth);
        out.u8(self.main_thread.0);
        self.request.encode(out);
        self.snap.encode(out);
        self.anchor.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            offset: Point::decode(input)?,
            min: Point::decode(input)?,
            max: Point::decode(input)?,
            allow_x: input.bool()?,
            allow_y: input.bool()?,
            chain_x: input.bool()?,
            chain_y: input.bool()?,
            smooth: input.bool()?,
            main_thread: MainThreadReasons(input.u8()?),
            request: Option::<ScrollRequest>::decode(input)?,
            snap: Option::<crate::snap::SnapPoints>::decode(input)?,
            anchor: Option::<ScrollAnchorHint>::decode(input)?,
        })
    }
}

impl Wire for Scrollbars {
    fn encode(&self, out: &mut Encoder) {
        out.bool(self.vertical).bool(self.horizontal);
        wire_f32(out, self.thickness);
        wire_f32(out, self.min_thumb);
        self.thumb.encode(out);
        self.track.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            vertical: input.bool()?,
            horizontal: input.bool()?,
            thickness: read_f32(input)?,
            min_thumb: read_f32(input)?,
            thumb: Color::decode(input)?,
            track: Color::decode(input)?,
        })
    }
}

impl Wire for Layer {
    fn encode(&self, out: &mut Encoder) {
        self.id.encode(out);
        self.parent.map(|p| p.0).encode(out);
        self.bounds.encode(out);
        self.content_size.encode(out);
        self.transform.encode(out);
        self.transform_origin.encode(out);
        wire_f32(out, self.opacity);
        self.position.encode(out);
        out.bool(self.clips_children);
        self.content.encode(out);
        self.background.encode(out);
        self.scroll.encode(out);
        self.scrollbars.encode(out);
        self.blocking_wheel.encode(out);
        out.bool(self.hit_testable).bool(self.will_change);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        let id = LayerId::decode(input)?;
        let parent = Option::<u64>::decode(input)?.map(LayerId);
        let bounds = Rect::decode(input)?;
        let content_size = Size::decode(input)?;
        let transform = Transform::decode(input)?;
        let transform_origin = Point::decode(input)?;
        let opacity = read_f32(input)?;
        let position = Position::decode(input)?;
        let clips_children = input.bool()?;
        let content = Content::decode(input)?;
        let background = Color::decode(input)?;
        let scroll = Option::<ScrollProps>::decode(input)?;
        let scrollbars = Option::<Scrollbars>::decode(input)?;
        let blocking_wheel = Vec::<Rect>::decode(input)?;
        if blocking_wheel.len() > MAX_RECTS {
            return Err(DecodeError::TooLong);
        }
        Ok(Self {
            id,
            parent,
            bounds,
            content_size,
            transform,
            transform_origin,
            opacity,
            position,
            clips_children,
            content,
            background,
            scroll,
            scrollbars,
            blocking_wheel,
            hit_testable: input.bool()?,
            will_change: input.bool()?,
        })
    }
}

impl Wire for LayerTree {
    fn encode(&self, out: &mut Encoder) {
        out.u64(self.epoch).u64(self.document);
        self.viewport.encode(out);
        wire_f32(out, self.device_scale);
        self.background.encode(out);
        self.keyboard_target.map(|p| p.0).encode(out);
        out.bool(self.keyboard_scroll);
        out.bool(self.scroll_locked);
        self.layers.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> Result<Self, DecodeError> {
        let epoch = input.u64()?;
        let document = input.u64()?;
        let viewport = Size::decode(input)?;
        let device_scale = read_f32(input)?;
        let background = Color::decode(input)?;
        let keyboard_target = Option::<u64>::decode(input)?.map(LayerId);
        let keyboard_scroll = input.bool()?;
        let scroll_locked = input.bool()?;
        let layers = Vec::<Layer>::decode(input)?;
        if layers.len() > MAX_LAYERS {
            return Err(DecodeError::TooLong);
        }
        Ok(Self { epoch, document, viewport, device_scale, background, keyboard_target, keyboard_scroll, scroll_locked, layers })
    }
}
