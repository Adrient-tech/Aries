//! A [`vello_cpu`] backend for the [`anyrender`] 2D drawing abstraction.
//!
//! Aries changes: images are converted to premultiplied pixmaps once and
//! kept in a bounded cache (see `image_convert`), instead of being converted
//! again for every draw.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod glyph;
mod image_convert;
mod image_renderer;
mod scene;

#[cfg(feature = "filters")]
mod filters;

pub use glyph::{GlyphInkBounds, GlyphMeasurer, GlyphRepresentation};
pub use image_convert::{clear_image_cache, image_cache_bytes};
pub use image_renderer::VelloCpuImageRenderer;
pub use scene::VelloCpuScenePainter;
