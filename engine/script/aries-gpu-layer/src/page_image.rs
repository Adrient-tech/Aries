//! The page image kept on the GPU.
//!
//! When GPU raster runs on the window's own device, the finished page image is
//! a wgpu texture and goes to the window as one, instead of being read back to
//! system memory and uploaded again.

use std::sync::Arc;

/// One rasterized viewport.
pub struct GpuPageImage {
    /// RGBA8, straight alpha (what the raster backend writes), top-down.
    pub texture: wgpu::Texture,
    pub width: u32,
    pub height: u32,
    /// The canvas color is opaque, so straight and premultiplied alpha are the
    /// same and the window may draw the texture as it is.
    pub opaque: bool,
    /// The raster ring reuses the texture once only this reference is left.
    pub lease: Arc<()>,
}

impl GpuPageImage {
    /// The window may draw `texture` directly (no alpha fix-up pass needed).
    pub fn is_directly_drawable(&self) -> bool {
        self.opaque
    }
}
