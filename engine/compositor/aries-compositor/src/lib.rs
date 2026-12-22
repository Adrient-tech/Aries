//! Aries compositor.
//!
//! A layer tree comes from the renderer in a commit. The compositor thread
//! owns it from then on: it applies scroll offsets, ticks transform and
//! opacity animations, keeps tiles rastered around the visible area and
//! publishes a frame at display rate, while the page thread may be busy.
//!
//! Set `ARIES_COMPOSITOR=0` to turn it off (see [`enabled`]).

pub mod animation;
pub mod frame;
pub mod geometry;
pub mod layer;
pub mod layerize;
pub mod protocol;
pub mod raster;
pub mod scroll;
pub mod snap;
pub mod thread;
pub mod tiles;

pub use animation::{AnimationCommand, AnimationEvent, AnimationEventKind, AnimationSpec};
pub use frame::{Frame, Quad, QuadSource, ScrollbarHit};
pub use geometry::{Point, Rect, Size, Transform};
pub use layer::{Color, Content, Layer, LayerId, LayerTree, Position, ScrollAnchorHint, ScrollProps, Scrollbars};
pub use layerize::{Candidate, Layerizer, PageFacts};
pub use raster::{RasterError, TileBuffer, TileJob, TilePixels, TileRaster};
pub use scroll::{Forward, InputEvent, ScrollReport};
pub use thread::{Compositor, CompositorEvent, CompositorHandle, Config, enabled};

#[cfg(test)]
mod tests;
