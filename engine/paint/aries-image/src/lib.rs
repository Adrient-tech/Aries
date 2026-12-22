//! Bounded raster buffers, image codecs, and SVG image metadata.
//!
//! This crate deliberately does not know about DOM, layout, paint snapshots,
//! or protocol commands. It owns metadata-only probes and bounded decode
//! contracts; renderer resource owners decide when and how long results live.

mod animation;
mod avif;
mod bounded;
mod budget;
mod exif;
mod jpeg;
mod jxl;
mod png;
mod raster;
mod remote;
mod rgba;
mod svg;

pub use remote::{
    RemoteAnimationDecoder, RemoteRasterDecoder, set_remote_animation_decoder,
    set_remote_raster_decoder,
};

pub use animation::{
    AnimatedImage, AnimationFrame, AnimationLoops, AnimationTimeline, FramePosition,
    MAX_ANIMATION_DECODED_BYTES, MAX_ANIMATION_FRAMES, MIN_DISPLAY_DELAY_MS,
    decode_animated_image, decode_animated_image_with_limit, is_animated_image,
};
pub use budget::{MAX_DECODED_RGBA_BYTES, MAX_ENCODED_IMAGE_BYTES};
pub use jpeg::{EncodedJpeg, JpegDecodeError, JpegEncodeError, decode_jpeg, encode_jpeg};
pub use png::{
    EncodedPng, PngDecodeError, PngEncodeError, PngEncodeOptions, decode_png, encode_png,
    encode_png_rgba8, encode_png_rgba8_with_options, encode_png_with_options,
};
pub use raster::{
    DecodedRasterImage, RasterDecodeError, RasterImageFormat, RasterImageMetadata,
    decode_raster_image, decode_raster_image_with_metadata, is_supported_image_mime,
    probe_raster_image, raster_image_dimensions,
};
pub use rgba::{GAUSSIAN_BLUR_OUTSET, RgbaImage, RgbaImageError, validate_gaussian_blur};
pub use svg::{
    MAX_ENCODED_SVG_BYTES, SvgDecodeError, SvgImageMetadata, probe_svg_image,
    svg_image_metadata_from_root_attributes,
};
