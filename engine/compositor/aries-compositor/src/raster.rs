//! The interface between the compositor and whatever draws layer content into
//! pixels. The compositor never rasters on its own thread: it asks a
//! `TileRaster` for tiles from a small pool of worker threads.
//!
//! Implementations:
//! - in the browser process, one that walks the layer's display list with the
//!   GPU raster path (see `.agents/design/gpu-compositor-contract.md`);
//! - for a page in a renderer process, one that sends a tile request over the
//!   renderer channel and waits for the reply (see `protocol.rs`).

use std::any::Any;
use std::sync::Arc;

use crate::geometry::Rect;
use crate::layer::LayerId;

/// Pixels of one tile.
pub enum TilePixels {
    /// Premultiplied BGRA8, rows top to bottom, `width * 4` bytes per row.
    Bgra(Vec<u8>),
    /// A texture or other backend object only the presenter understands
    /// (GPU raster output). The presenter downcasts it.
    Gpu(Arc<dyn GpuTile>),
}

pub trait GpuTile: Send + Sync {
    /// Bytes of video memory held, used for the tile memory budget.
    fn byte_len(&self) -> usize;
    fn as_any(&self) -> &dyn Any;
}

pub struct TileBuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: TilePixels,
}

impl TileBuffer {
    pub fn byte_len(&self) -> usize {
        match &self.pixels {
            TilePixels::Bgra(bytes) => bytes.len(),
            TilePixels::Gpu(tile) => tile.byte_len(),
        }
    }

    /// Checks a CPU buffer against its declared size. A renderer is untrusted.
    pub fn validate(&self) -> bool {
        match &self.pixels {
            TilePixels::Bgra(bytes) => {
                u64::from(self.width) * u64::from(self.height) * 4 == bytes.len() as u64
                    && self.width > 0
                    && self.height > 0
            }
            TilePixels::Gpu(_) => true,
        }
    }
}

/// Identifies one tile of one layer at one raster scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub layer: LayerId,
    /// 0 = full resolution, 1 = low resolution (a quarter of the linear scale).
    pub level: u8,
    /// Raster scale in 1/64 steps.
    pub scale_q: u32,
    pub ix: i32,
    pub iy: i32,
}

/// One tile to draw.
#[derive(Clone, Debug)]
pub struct TileJob {
    pub key: TileKey,
    /// Document the layer belongs to (a renderer drops requests for old documents).
    pub document: u64,
    /// Content version of the layer; the raster must show exactly this version.
    pub version: u64,
    /// Area of layer content to draw, in the layer's content space (CSS px).
    pub rect: Rect,
    /// Device pixels per CSS pixel.
    pub scale: f32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug)]
pub enum RasterError {
    /// The content is gone or newer; the tile will be requested again if still needed.
    Stale,
    Failed(String),
}

/// Draws tiles. Called from compositor worker threads; may block (a remote
/// implementation waits for its renderer).
pub trait TileRaster: Send + Sync + 'static {
    fn raster(&self, job: &TileJob) -> Result<TileBuffer, RasterError>;

    /// Called on a worker thread when the job was dropped before it ran or
    /// while it ran, so a remote renderer can cancel it.
    /// True when `raster` can draw a region at any scale. When false (the
    /// default) the compositor asks for the device scale only and applies a
    /// layer's own scale (a scale animation, a zoomed ancestor) when drawing.
    fn arbitrary_scale(&self) -> bool {
        false
    }

    fn cancel(&self, _job: &TileJob) {}
}
