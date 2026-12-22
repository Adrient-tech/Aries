//! A hardware-decoded video frame as dmabuf planes.

use std::{any::Any, os::fd::OwnedFd, sync::Arc};

/// YUV to RGB matrix of a stream (from its color space tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMatrix {
    Bt601,
    Bt709,
    Bt2020,
}

/// One plane of a surface: Y is plane 0, interleaved CbCr is plane 1.
pub struct VideoPlane {
    /// A duplicate of the dmabuf descriptor this plane lives in.
    pub fd: OwnedFd,
    pub offset: u32,
    pub pitch: u32,
}

/// A decoded picture exported from the decoder (VA-API `vaExportSurfaceHandle`
/// through FFmpeg's DRM PRIME mapping). Nothing is copied: the planes are the
/// decoder's own GPU memory.
pub struct VideoSurface {
    pub width: u32,
    pub height: u32,
    /// DRM fourcc of the whole picture: `NV12` (8 bit) or `P010` (10 bit).
    pub fourcc: u32,
    /// DRM format modifier (tiling / compression) of the buffer.
    pub modifier: u64,
    pub planes: Vec<VideoPlane>,
    pub matrix: ColorMatrix,
    /// Full range (0..255) instead of limited range (16..235 / 16..240).
    pub full_range: bool,
    /// 8 or 10.
    pub bit_depth: u8,
    /// Transfer function, primaries and peak light of the stream. The window
    /// path tone-maps PQ and HLG pictures to SDR sRGB while converting YUV
    /// (see `hdr.rs`).
    pub hdr: crate::HdrInfo,
    /// Keeps the decoder's surface from being recycled until the GPU has
    /// converted this picture.
    pub keep_alive: Arc<dyn Any + Send + Sync>,
}

pub const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");
pub const DRM_FORMAT_P010: u32 = u32::from_le_bytes(*b"P010");
/// `DRM_FORMAT_R8` and `DRM_FORMAT_GR88` / `R16` / `GR1616`: the formats of the
/// single planes, used to import luma and chroma as separate images.
pub const DRM_FORMAT_R8: u32 = u32::from_le_bytes(*b"R8  ");
pub const DRM_FORMAT_GR88: u32 = u32::from_le_bytes(*b"GR88");
pub const DRM_FORMAT_R16: u32 = u32::from_le_bytes(*b"R16 ");
pub const DRM_FORMAT_GR1616: u32 = u32::from_le_bytes(*b"GR32");
