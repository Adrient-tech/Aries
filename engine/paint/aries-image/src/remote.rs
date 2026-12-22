//! Optional out-of-process decoding. The browser installs a decoder that runs
//! the same codecs in a sandboxed helper process (see the process-model design
//! note); this crate then calls it first and falls back to decoding in process
//! when it returns `None`. Nothing is installed by default.

use std::sync::OnceLock;

use crate::{AnimatedImage, RasterImageMetadata};

/// Decodes `bytes` (whose probed metadata is given) to RGBA8 of exactly
/// `metadata.width * metadata.height * 4` bytes, or `None` to decode locally.
pub type RemoteRasterDecoder = fn(&[u8], &RasterImageMetadata) -> Option<Vec<u8>>;

/// Decodes an animation with a decoded-byte limit, or `None` to decode locally.
pub type RemoteAnimationDecoder = fn(&[u8], usize) -> Option<AnimatedImage>;

static RASTER: OnceLock<RemoteRasterDecoder> = OnceLock::new();
static ANIMATION: OnceLock<RemoteAnimationDecoder> = OnceLock::new();

/// Installs the out-of-process raster decoder. Only the first call has an effect.
pub fn set_remote_raster_decoder(decoder: RemoteRasterDecoder) {
    let _ = RASTER.set(decoder);
}

/// Installs the out-of-process animation decoder. Only the first call has an effect.
pub fn set_remote_animation_decoder(decoder: RemoteAnimationDecoder) {
    let _ = ANIMATION.set(decoder);
}

pub(crate) fn remote_raster() -> Option<RemoteRasterDecoder> {
    RASTER.get().copied()
}

pub(crate) fn remote_animation() -> Option<RemoteAnimationDecoder> {
    ANIMATION.get().copied()
}
