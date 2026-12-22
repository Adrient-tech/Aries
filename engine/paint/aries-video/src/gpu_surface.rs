//! Export of VA-API decoded pictures as dmabuf planes (no copy).
//!
//! FFmpeg maps a VA-API surface to DRM PRIME with `av_hwframe_map`, which calls
//! `vaExportSurfaceHandle` (separate layers, read only) and waits for the
//! decode to finish. The mapping gives dmabuf descriptors for the Y plane and
//! the interleaved CbCr plane (NV12, or P010 for 10-bit streams). Descriptors
//! are duplicated so the surface is a self-contained `VideoSurface`; the
//! mapped frame stays alive in `keep_alive` so the decoder cannot recycle the
//! surface while the GPU still reads it.

use std::{
    os::fd::{BorrowedFd, OwnedFd},
    sync::Arc,
};

use aries_gpu_layer::{ColorMatrix, HdrInfo, VideoPlane, VideoSurface};
use rsmpeg::ffi;

// C layout of libavutil/hwcontext_drm.h (stable ABI).
#[repr(C)]
struct DrmObject {
    fd: i32,
    size: usize,
    format_modifier: u64,
}

#[repr(C)]
struct DrmPlane {
    object_index: i32,
    offset: isize,
    pitch: isize,
}

#[repr(C)]
struct DrmLayer {
    format: u32,
    nb_planes: i32,
    planes: [DrmPlane; 4],
}

#[repr(C)]
struct DrmDescriptor {
    nb_objects: i32,
    objects: [DrmObject; 4],
    nb_layers: i32,
    layers: [DrmLayer; 4],
}

const FOURCC_R8: u32 = u32::from_le_bytes(*b"R8  ");
const FOURCC_GR88: u32 = u32::from_le_bytes(*b"GR88");
const FOURCC_R16: u32 = u32::from_le_bytes(*b"R16 ");
const FOURCC_GR1616: u32 = u32::from_le_bytes(*b"GR32");
const FOURCC_NV12: u32 = u32::from_le_bytes(*b"NV12");
const FOURCC_P010: u32 = u32::from_le_bytes(*b"P010");

/// Zero-copy video imports decoder frames through EGL, so it needs
/// `ARIES_GPU_LAYERS=1` and is off with `ARIES_GPU_VIDEO=0`.
pub(crate) fn enabled() -> bool {
    aries_gpu_layer::interop_enabled()
        && aries_gpu_layer::shared_gpu().is_some()
        && std::env::var("ARIES_GPU_VIDEO").map_or(true, |value| value != "0")
}

/// Owns the mapped DRM frame; frees it (which unmaps and closes the
/// descriptors FFmpeg exported) when the last reference goes.
struct MappedFrame(*mut ffi::AVFrame);

// SAFETY: the frame is only read after creation and FFmpeg frames are
// reference counted; no thread mutates it.
unsafe impl Send for MappedFrame {}
unsafe impl Sync for MappedFrame {}

impl Drop for MappedFrame {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `av_frame_alloc` and is freed once.
        unsafe { ffi::av_frame_free(&mut self.0) };
    }
}

/// Export `frame` (a `AV_PIX_FMT_VAAPI` picture) as dmabuf planes. `None` when
/// the driver cannot export it; the caller then reads the picture back.
pub(crate) fn export(frame: &ffi::AVFrame) -> Option<VideoSurface> {
    // SAFETY: `frame` is a valid VA-API frame; the descriptor read below is
    // valid while the mapped frame lives, and every descriptor is duplicated.
    unsafe {
        let mut mapped = ffi::av_frame_alloc();
        if mapped.is_null() {
            return None;
        }
        (*mapped).format = ffi::AV_PIX_FMT_DRM_PRIME;
        if ffi::av_hwframe_map(mapped, frame, ffi::AV_HWFRAME_MAP_READ as i32) < 0 {
            ffi::av_frame_free(&mut mapped);
            return None;
        }
        let owner = MappedFrame(mapped);
        let descriptor = (*mapped).data[0] as *const DrmDescriptor;
        if descriptor.is_null() {
            return None;
        }
        let descriptor = &*descriptor;
        // Separate layers: layer 0 is luma, layer 1 is interleaved chroma.
        if descriptor.nb_layers != 2 || descriptor.nb_objects < 1 {
            return None;
        }
        let (luma, chroma) = (&descriptor.layers[0], &descriptor.layers[1]);
        let (fourcc, bit_depth) = match (luma.format, chroma.format) {
            (FOURCC_R8, FOURCC_GR88) => (FOURCC_NV12, 8),
            (FOURCC_R16, FOURCC_GR1616) => (FOURCC_P010, 10),
            _ => return None,
        };
        if luma.nb_planes != 1 || chroma.nb_planes != 1 {
            return None;
        }
        let modifier = descriptor.objects[0].format_modifier;
        let mut planes = Vec::with_capacity(2);
        for layer in [luma, chroma] {
            let plane = &layer.planes[0];
            let object = descriptor.objects.get(usize::try_from(plane.object_index).ok()?)?;
            if object.format_modifier != modifier {
                return None;
            }
            let fd = BorrowedFd::borrow_raw(object.fd).try_clone_to_owned().ok()?;
            planes.push(VideoPlane {
                fd: OwnedFd::from(fd),
                offset: u32::try_from(plane.offset).ok()?,
                pitch: u32::try_from(plane.pitch).ok()?,
            });
        }
        let (width, height) = (u32::try_from(frame.width).ok()?, u32::try_from(frame.height).ok()?);
        Some(VideoSurface {
            width,
            height,
            fourcc,
            modifier,
            planes,
            matrix: matrix_of(frame),
            full_range: frame.color_range == ffi::AVCOL_RANGE_JPEG,
            bit_depth,
            hdr: hdr_of(frame),
            keep_alive: Arc::new(owner),
        })
    }
}

/// Matrix from the stream's tag; untagged streams follow the common rule
/// (HD is BT.709, SD is BT.601).
fn matrix_of(frame: &ffi::AVFrame) -> ColorMatrix {
    match frame.colorspace {
        ffi::AVCOL_SPC_BT709 => ColorMatrix::Bt709,
        ffi::AVCOL_SPC_BT2020_NCL | ffi::AVCOL_SPC_BT2020_CL => ColorMatrix::Bt2020,
        ffi::AVCOL_SPC_BT470BG | ffi::AVCOL_SPC_SMPTE170M | ffi::AVCOL_SPC_SMPTE240M => {
            ColorMatrix::Bt601
        }
        _ if frame.height >= 720 || frame.width >= 1280 => ColorMatrix::Bt709,
        _ => ColorMatrix::Bt601,
    }
}

/// Transfer function, primaries and peak light of a decoded picture. The peak
/// is MaxCLL when the stream has content light metadata, else the mastering
/// display's maximum luminance, else `None` (PQ then assumes 1000 nits).
pub(crate) fn hdr_of(frame: &ffi::AVFrame) -> HdrInfo {
    HdrInfo::from_av(
        frame.color_trc as i32,
        frame.color_primaries as i32,
        peak_nits_of(frame),
    )
}

fn peak_nits_of(frame: &ffi::AVFrame) -> Option<f32> {
    // SAFETY: `frame` is a valid frame; side data, when present, is a buffer
    // of the documented struct that lives as long as the frame.
    unsafe {
        let light = ffi::av_frame_get_side_data(frame, ffi::AV_FRAME_DATA_CONTENT_LIGHT_LEVEL);
        if !light.is_null()
            && (*light).size >= std::mem::size_of::<ffi::AVContentLightMetadata>()
            && !(*light).data.is_null()
        {
            let metadata = &*((*light).data as *const ffi::AVContentLightMetadata);
            if metadata.MaxCLL > 0 {
                return Some(metadata.MaxCLL as f32);
            }
        }
        let mastering =
            ffi::av_frame_get_side_data(frame, ffi::AV_FRAME_DATA_MASTERING_DISPLAY_METADATA);
        if !mastering.is_null()
            && (*mastering).size >= std::mem::size_of::<ffi::AVMasteringDisplayMetadata>()
            && !(*mastering).data.is_null()
        {
            let metadata = &*((*mastering).data as *const ffi::AVMasteringDisplayMetadata);
            if metadata.has_luminance != 0 && metadata.max_luminance.den > 0 {
                let nits = metadata.max_luminance.num as f32 / metadata.max_luminance.den as f32;
                if nits > 0.0 {
                    return Some(nits);
                }
            }
        }
    }
    None
}
