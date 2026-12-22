// SPDX-License-Identifier: MIT OR Apache-2.0
//
// Narrowly adapted from DioxusLabs/blitz commit
// d788124ab881f9bb537cb452ec1d837604a374a8:
// - examples/screenshot.rs
// - packages/blitz-paint/src/render.rs
// - crates/anyrender_svg (parsed SVG tree execution)
// The source project is licensed MIT OR Apache-2.0.

//! Vello CPU pixel rendering, RGBA readback and bounded software-filter surfaces.

mod damage;
mod filters;
mod gpu;
pub use gpu::{
    GpuRasterRegion, GpuRasterStatus, gpu_raster_status, raster_snapshot_region_to_gpu,
    raster_snapshot_to_gpu,
};
mod plane3d;
mod shadows;
mod strips;
mod svg_filter;
mod svg_image;
#[cfg(test)]
mod tests;

#[cfg(feature = "aries")]
use crate::geometry::to_backend_rect;
use crate::geometry::{device_transform, to_backend_shape, translate_fragment};
use crate::scene::{paint_fragment, sanitize_unit, to_backend_blend_mode, to_backend_color};
use crate::validation::validate_fragment_stream;
use crate::{PaintError, RasterImage};
use anyrender::ImageRenderer;
use anyrender::PaintScene;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use filters::{apply_software_color_filter, filter_input_bounds, is_software_color_filter};
use aries_layout::{PaintCaptureSurface, PaintColor, PaintFilter, PaintFragment, PaintSnapshot};
use peniko::kurbo::{Affine, Rect, Shape};
use peniko::{
    Blob, Extend, Fill, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality,
    ImageSampler,
};
#[cfg(feature = "aries")]
use std::ops::Range;
use std::sync::Arc;
use svg_filter::{FilterArea, FilterImage, FilterPlan};
use svg_image::SvgImageRasterCache;

/// Maximum estimated RGBA bytes simultaneously owned by the output and nested
/// filter surfaces in one raster call.
pub const MAX_TRANSIENT_RASTER_BYTES: usize = 256 * 1024 * 1024;

/// The device-pixel dimensions and storage size of a tightly packed 32-bit target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RasterBufferLayout {
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
}

impl RasterBufferLayout {
    fn bounds(self) -> Rect {
        Rect::new(0.0, 0.0, f64::from(self.width), f64::from(self.height))
    }
}

/// The channel order of a caller's straight-alpha pixel buffer.
#[derive(Clone, Copy)]
pub enum RasterPixelFormat {
    Rgba8,
    Bgra8,
}

/// Rasterizes a native SVG image into row-major, straight-alpha RGBA8 pixels.
pub fn raster_svg_scene(
    scene: &aries_layout::svg::SvgPaintScene,
    width: u32,
    height: u32,
) -> Result<RasterImage, PaintError> {
    let mut snapshot = PaintSnapshot::new(
        aries_layout::PaintViewport::new(width, height, 1.0),
        aries_layout::PaintColor::TRANSPARENT,
    );
    let size = scene.size();
    scene.paint_image(
        &mut snapshot,
        aries_layout::LayoutTransform2D::scale(
            f64::from(width) / f64::from(size.width),
            f64::from(height) / f64::from(size.height),
        ),
    );
    raster_snapshot(&snapshot)
}

/// Rasterizes an owned snapshot to row-major, straight-alpha RGBA8 pixels with Vello CPU.
pub fn raster_snapshot(snapshot: &PaintSnapshot) -> Result<RasterImage, PaintError> {
    let (dimensions, _) = validated_snapshot_layout(snapshot)?;
    let mut rgba = vec![0; dimensions.byte_len];
    render_snapshot(snapshot, dimensions, &mut rgba)?;
    unpremultiply::<false>(&mut rgba);
    Ok(RasterImage {
        width: dimensions.width,
        height: dimensions.height,
        rgba,
    })
}

/// Append a snapshot to an existing AnyRender scene in device pixels.
///
/// The snapshot's capture surface clips the appended content. Software
/// effects use bounded raster surfaces sized for the affected regions.
/// A paint error leaves the destination scene untouched.
pub fn append_snapshot_to_scene(
    scene: &mut impl PaintScene,
    snapshot: &PaintSnapshot,
) -> Result<(), PaintError> {
    let output = capture_bounds(snapshot.surface)?;
    validate_fragment_stream(snapshot)?;
    let mut recording = anyrender::Scene::new();
    recording.push_clip_layer(Affine::IDENTITY, &output);
    let mut resources = RasterPaintResources::new(0);
    paint_snapshot_contents(&mut recording, snapshot, output, &mut resources)?;
    recording.pop_layer();
    scene.append_scene(recording, Affine::IDENTITY);
    Ok(())
}

/// Computes the required device-pixel buffer layout before storage is allocated.
pub fn raster_buffer_layout(
    css_width: f32,
    css_height: f32,
    device_scale: f32,
) -> Result<RasterBufferLayout, PaintError> {
    let dimensions = validate_dimensions(PaintCaptureSurface::new(
        css_width,
        css_height,
        device_scale,
    ))?;
    validate_resource_budget(dimensions, 0)?;
    Ok(dimensions)
}

/// Rasterizes an owned snapshot to row-major, premultiplied RGBA8 pixels.
///
/// Canvas 2D compositing works on premultiplied values; reading them before
/// the straight-alpha conversion avoids a lossy unpremultiply round trip.
pub fn raster_snapshot_premultiplied(snapshot: &PaintSnapshot) -> Result<RasterImage, PaintError> {
    let (dimensions, _) = validated_snapshot_layout(snapshot)?;
    let mut rgba = vec![0; dimensions.byte_len];
    render_snapshot(snapshot, dimensions, &mut rgba)?;
    Ok(RasterImage {
        width: dimensions.width,
        height: dimensions.height,
        rgba,
    })
}

/// Paints directly into the caller's tightly packed pixel buffer.
/// The slice must contain exactly the number of bytes required by the snapshot.
pub fn raster_snapshot_into(
    snapshot: &PaintSnapshot,
    pixels: &mut [u8],
    format: RasterPixelFormat,
) -> Result<RasterBufferLayout, PaintError> {
    let (dimensions, _) = validated_snapshot_layout(snapshot)?;
    if pixels.len() != dimensions.byte_len {
        return Err(PaintError::UnexpectedBufferLength {
            expected: dimensions.byte_len,
            actual: pixels.len(),
        });
    }
    render_snapshot(snapshot, dimensions, pixels)?;
    convert_raster_output(pixels, format);
    Ok(dimensions)
}

/// Finds the affected device-pixel rows when a snapshot only changes raster
/// image contents. Anything that may change other paint or sample outside the
/// damaged rows conservatively invalidates the viewport.
///
/// The result spans from the first to the last damaged row. Use
/// [`raster_damage_ranges`] to keep rows between separate changes.
#[cfg(feature = "aries")]
pub fn raster_damage_rows(
    previous: &PaintSnapshot,
    current: &PaintSnapshot,
    layout: RasterBufferLayout,
) -> Range<u32> {
    let ranges = raster_damage_ranges(previous, current, layout);
    match (ranges.first(), ranges.last()) {
        (Some(first), Some(last)) => first.start..last.end,
        _ => 0..0,
    }
}

/// Like [`raster_damage_rows`], but returns each separate damaged span, sorted
/// and disjoint. Rows between two changes (for example a clock at the top and
/// an animation at the bottom) are not in the result, so finished rows that
/// did not change are kept as they are.
#[cfg(feature = "aries")]
pub fn raster_damage_ranges(
    previous: &PaintSnapshot,
    current: &PaintSnapshot,
    layout: RasterBufferLayout,
) -> Vec<Range<u32>> {
    /// Spans closer than this are painted as one; a hand-off costs more.
    const MERGE_GAP_ROWS: u32 = 16;
    fn add_rows(ranges: &mut Vec<Range<u32>>, bounds: Rect, layout: RasterBufferLayout, pad: f64) {
        // Widen to include the antialiasing fringe at transformed edges.
        if bounds.x1 > -2.0 && bounds.x0 < f64::from(layout.width) + 2.0 {
            let top = (bounds.y0.floor() - pad).max(0.0) as u32;
            let bottom = ((bounds.y1.ceil() + pad).max(0.0) as u32).min(layout.height);
            if top < bottom {
                ranges.push(top..bottom);
            }
        }
    }
    fn finish(mut ranges: Vec<Range<u32>>) -> Vec<Range<u32>> {
        ranges.sort_by_key(|range| range.start);
        let mut merged: Vec<Range<u32>> = Vec::with_capacity(ranges.len());
        for range in ranges {
            match merged.last_mut() {
                Some(last) if range.start <= last.end.saturating_add(MERGE_GAP_ROWS) => {
                    last.end = last.end.max(range.end);
                }
                _ => merged.push(range),
            }
        }
        merged
    }
    let full = vec![0..layout.height];
    if previous.viewport != current.viewport
        || previous.surface != current.surface
        || previous.raster_crop.is_some()
        || current.raster_crop.is_some()
        || previous.canvas_color != current.canvas_color
        || previous.fonts != current.fonts
        || previous.svg_images != current.svg_images
        || previous.images.len() != current.images.len()
    {
        return full;
    }
    let mut ranges: Vec<Range<u32>> = Vec::new();
    // Only the rows the changed fragments cover (old and new places).
    // `fragment_damage_rects` scans prefix/suffix in one pass and returns
    // an empty vec when the fragment lists are identical.
    let Some(rects) = damage::fragment_damage_rects(previous, current) else {
        return full;
    };
    for bounds in rects {
        if bounds.area() > 0.0 {
            add_rows(&mut ranges, bounds, layout, 0.0);
        }
    }
    if previous
        .images
        .iter()
        .zip(&current.images)
        .all(|(old, new)| Arc::ptr_eq(&old.image, &new.image))
    {
        return finish(ranges);
    }
    let scale = f64::from(current.surface.device_scale);
    let grid = current.pixel_grid();
    for fragment in &current.fragments {
        let (id, rect, transform) = match fragment {
            PaintFragment::PushLayer {
                filter: Some(_), ..
            } => return full,
            PaintFragment::Image(image) => (
                image.image,
                grid.snap_rect(image.destination).and_then(to_backend_rect),
                image.transform,
            ),
            PaintFragment::Tiles(tiles) => match tiles.source {
                aries_layout::PaintTileSource::Image(id, _) => (
                    id,
                    crate::scene::tiles::grid_coverage(tiles.grid, grid),
                    tiles.transform,
                ),
                _ => continue,
            },
            _ => continue,
        };
        let Some((old, new)) = previous.image(id).zip(current.image(id)) else {
            return full;
        };
        if Arc::ptr_eq(&old.image, &new.image) {
            continue;
        }
        let Some(rect) = rect else { return full };
        let bounds = device_transform(transform, scale).transform_rect_bbox(rect);
        if !bounds.is_finite() {
            return full;
        }
        add_rows(&mut ranges, bounds, layout, 2.0);
    }
    finish(ranges)
}

/// Repaints full-width rows of an existing viewport buffer, rounded out to
/// backend tile rows. Other rows retain the pixels established by damage
/// tracking. Filter-bearing snapshots use the regular full-surface path.
#[cfg(feature = "aries")]
pub fn raster_snapshot_rows_into(
    snapshot: &PaintSnapshot,
    pixels: &mut [u8],
    format: RasterPixelFormat,
    rows: Range<u32>,
) -> Result<RasterBufferLayout, PaintError> {
    raster_snapshot_ranges_into(snapshot, pixels, format, std::slice::from_ref(&rows))
}

/// Repaints several separate spans of rows of an existing viewport buffer.
/// Rows outside the spans keep their pixels (finished strips that did not
/// change are not painted again). Spans may be unsorted or overlap; each is
/// rounded out to backend tile rows. On the GPU path and for software color
/// filters the spans are painted as one span from the first to the last row.
#[cfg(feature = "aries")]
pub fn raster_snapshot_ranges_into(
    snapshot: &PaintSnapshot,
    pixels: &mut [u8],
    format: RasterPixelFormat,
    ranges: &[Range<u32>],
) -> Result<RasterBufferLayout, PaintError> {
    let (layout, filter_depth) = validated_snapshot_layout(snapshot)?;
    if pixels.len() != layout.byte_len {
        return Err(PaintError::UnexpectedBufferLength {
            expected: layout.byte_len,
            actual: pixels.len(),
        });
    }
    // Vello CPU rasterizes 4-pixel-high tile rows. Keep the original device
    // alignment so edges take the same coverage path as a full viewport.
    let ranges = strips::normalize_ranges(ranges, layout.height);
    let (Some(first), Some(last)) = (ranges.first(), ranges.last()) else {
        return Ok(layout);
    };
    let (start, end) = (first.start, last.end);
    // Color-matrix filters run on a separate whole-layer image, so they keep
    // the single full-surface renderer.
    let software_filter = filter_depth > 0
        && snapshot.fragments.iter().any(|fragment| {
            matches!(fragment, PaintFragment::PushLayer { filter: Some(filter), .. }
                if filters::is_software_color_filter(filter))
        });
    if software_filter {
        render_snapshot(snapshot, layout, pixels)?;
        convert_raster_output(pixels, format);
        return Ok(layout);
    }
    let gpu_usable = filter_depth == 0 && gpu::available(layout.width, end - start);
    if !gpu_usable {
        // CPU path: paint the damaged spans as strips on the persistent
        // worker pool. Each strip renders a little extra (the filter reach)
        // so blurred edges match a single full render.
        let margin = damage::filter_margin(snapshot).ceil() as u32;
        strips::render_ranges(snapshot, layout, pixels, &ranges, margin, format)?;
        return Ok(layout);
    }
    if start == 0 && end == layout.height {
        render_snapshot(snapshot, layout, pixels)?;
        convert_raster_output(pixels, format);
        return Ok(layout);
    }
    let row_bytes = layout.width as usize * 4;
    let target = &mut pixels[start as usize * row_bytes..end as usize * row_bytes];
    let region = RasterBufferLayout {
        width: layout.width,
        height: end - start,
        byte_len: target.len(),
    };
    let mut recording = anyrender::Scene::new();
    let mut resources = RasterPaintResources::for_raster(layout.byte_len);
    paint_fragment_stream(
        &mut recording,
        snapshot,
        &snapshot.fragments,
        f64::from(snapshot.surface.device_scale),
        Rect::new(
            0.0,
            f64::from(start),
            f64::from(layout.width),
            f64::from(end),
        ),
        &mut resources,
    )?;
    let offset = Affine::translate((0.0, -f64::from(start)));
    if gpu::available(region.width, region.height) {
        let bounds = region.bounds();
        let canvas_color = snapshot.canvas_color;
        let rendered = gpu::render(region.width, region.height, target, |scene| {
            paint_canvas(scene, canvas_color, bounds);
            scene.append_scene(recording, offset);
        });
        if !rendered {
            // The GPU failed and turned itself off: paint this frame on the
            // CPU now instead of leaving the damaged rows blank.
            render_snapshot(snapshot, layout, pixels)?;
            convert_raster_output(pixels, format);
            return Ok(layout);
        }
        convert_gpu_output(target, format);
        return Ok(layout);
    }
    let mut renderer = VelloCpuImageRenderer::new(region.width, region.height);
    renderer.render(
        |scene| {
            paint_canvas(scene, snapshot.canvas_color, region.bounds());
            scene.append_scene(recording, offset);
        },
        target,
    );
    convert_raster_output(target, format);
    Ok(layout)
}

/// Paints a single device-pixel rectangle of `snapshot` into `pixels` on the
/// CPU without cloning or shifting the snapshot's fragment list.
#[cfg(feature = "aries")]
pub fn raster_snapshot_region_into(
    snapshot: &PaintSnapshot,
    pixels: &mut [u8],
    format: RasterPixelFormat,
    region: GpuRasterRegion,
) -> Result<RasterBufferLayout, PaintError> {
    let (layout, _) = validated_snapshot_layout(snapshot)?;
    let byte_len = region
        .width
        .checked_mul(region.height)
        .and_then(|px| px.checked_mul(4))
        .map(|bytes| bytes as usize)
        .ok_or(PaintError::UnexpectedBufferLength {
            expected: usize::MAX,
            actual: pixels.len(),
        })?;
    if region.width == 0 || region.height == 0 || pixels.len() != byte_len {
        return Err(PaintError::UnexpectedBufferLength {
            expected: byte_len,
            actual: pixels.len(),
        });
    }
    let output = Rect::new(
        f64::from(region.x),
        f64::from(region.y),
        f64::from(region.x.saturating_add(region.width)),
        f64::from(region.y.saturating_add(region.height)),
    );
    let mut recording = anyrender::Scene::new();
    let mut resources = RasterPaintResources::for_raster(layout.byte_len);
    paint_fragment_stream(
        &mut recording,
        snapshot,
        &snapshot.fragments,
        f64::from(snapshot.surface.device_scale),
        output,
        &mut resources,
    )?;
    let offset = Affine::translate((-f64::from(region.x), -f64::from(region.y)));
    let target_layout = RasterBufferLayout {
        width: region.width,
        height: region.height,
        byte_len,
    };
    strips::render_with_worker(
        region.width,
        region.height,
        snapshot.canvas_color,
        target_layout.bounds(),
        recording,
        offset,
        pixels,
    );
    convert_raster_output(pixels, format);
    Ok(target_layout)
}

/// GPU output is already straight alpha; only the channel order may change.
fn convert_gpu_output(pixels: &mut [u8], format: RasterPixelFormat) {
    if matches!(format, RasterPixelFormat::Bgra8) {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
    }
}

fn convert_raster_output(pixels: &mut [u8], format: RasterPixelFormat) {
    match format {
        RasterPixelFormat::Rgba8 => unpremultiply::<false>(pixels),
        RasterPixelFormat::Bgra8 => unpremultiply::<true>(pixels),
    }
}

fn validated_snapshot_layout(
    snapshot: &PaintSnapshot,
) -> Result<(RasterBufferLayout, usize), PaintError> {
    let dimensions = validate_dimensions(snapshot.surface)?;
    let filter_depth = validate_fragment_stream(snapshot)?;
    validate_resource_budget(dimensions, filter_depth)?;
    Ok((dimensions, filter_depth))
}

/// Paints premultiplied RGBA into the supplied pixel buffer.
fn render_snapshot(
    snapshot: &PaintSnapshot,
    dimensions: RasterBufferLayout,
    pixels: &mut [u8],
) -> Result<(), PaintError> {
    let mut result = Ok(());
    // Filters run on the CPU renderer only; everything else uses the GPU
    // when one is present.
    let gpu_ok = gpu::available(dimensions.width, dimensions.height)
        && validate_fragment_stream(snapshot).is_ok_and(|depth| depth == 0);
    if gpu_ok
        && gpu::render(dimensions.width, dimensions.height, pixels, |scene| {
            let mut resources = RasterPaintResources::for_raster(dimensions.byte_len);
            result = paint_snapshot_contents(scene, snapshot, dimensions.bounds(), &mut resources);
            if result.is_err() {
                scene.reset();
            }
        })
    {
        // Callers expect premultiplied pixels from this function.
        premultiply(pixels);
        return result;
    }
    let mut renderer = VelloCpuImageRenderer::new(dimensions.width, dimensions.height);
    renderer.render(
        |scene| {
            let mut resources = RasterPaintResources::for_raster(dimensions.byte_len);
            result = paint_snapshot_contents(scene, snapshot, dimensions.bounds(), &mut resources);
            if result.is_err() {
                scene.reset();
            }
        },
        pixels,
    );
    result
}

fn premultiply(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        if alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
    }
}

fn paint_snapshot_contents(
    scene: &mut impl PaintScene,
    snapshot: &PaintSnapshot,
    output: Rect,
    resources: &mut RasterPaintResources,
) -> Result<(), PaintError> {
    paint_canvas(scene, snapshot.canvas_color, output);
    paint_fragment_stream(
        scene,
        snapshot,
        &snapshot.fragments,
        f64::from(snapshot.surface.device_scale),
        output,
        resources,
    )
}

// Vello's Pixmap stores premultiplied channels; RasterImage and our software
// color filters consume straight-alpha RGBA. Convert at each backend readback.
// `(channel * 255 + alpha / 2) / alpha` is exact with a multiplication by a
// per-alpha reciprocal: with `m = 2^24 / alpha + 1` the product `n * m >> 24`
// equals `n / alpha` for every `n < 65536` and `alpha < 255` (the error term
// `n * (m * alpha - 2^24)` stays below `2^24`). The loop has no integer
// division, and opaque and transparent pixels take a short path.
const fn reciprocal_table() -> [u32; 256] {
    let mut table = [0_u32; 256];
    let mut alpha = 1_u32;
    while alpha < 256 {
        table[alpha as usize] = (1_u32 << 24) / alpha + 1;
        alpha += 1;
    }
    table
}

static RECIPROCALS: [u32; 256] = reciprocal_table();

fn unpremultiply<const BGRA: bool>(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        match pixel[3] {
            255 => {}
            0 => pixel[..3].fill(0),
            alpha => {
                let reciprocal = u64::from(RECIPROCALS[usize::from(alpha)]);
                let half = u32::from(alpha) / 2;
                for channel in &mut pixel[..3] {
                    let numerator = u32::from(*channel) * 255 + half;
                    *channel = ((u64::from(numerator) * reciprocal) >> 24).min(255) as u8;
                }
            }
        }
        if BGRA {
            pixel.swap(0, 2);
        }
    }
}

#[cfg(test)]
mod unpremultiply_tests {
    use super::*;

    #[test]
    fn reciprocal_matches_division_for_every_pixel_value() {
        for alpha in 0..=255_u8 {
            for channel in 0..=255_u8 {
                let mut pixel = [channel, channel, channel, alpha];
                unpremultiply::<false>(&mut pixel);
                let expected = match alpha {
                    0 => 0,
                    255 => channel,
                    a => ((u16::from(channel) * 255 + u16::from(a) / 2) / u16::from(a)).min(255) as u8,
                };
                assert_eq!(pixel[0], expected, "channel {channel} alpha {alpha}");
            }
        }
    }
}

fn validate_resource_budget(
    dimensions: RasterBufferLayout,
    max_filter_depth: usize,
) -> Result<(), PaintError> {
    // Reserve the CPU framebuffer and a conservative allowance for nested
    // filters. Effect execution checks the size of its actual work surfaces.
    let surface_count = max_filter_depth.saturating_add(1);
    let required_bytes = dimensions.byte_len.saturating_mul(surface_count);
    if required_bytes > MAX_TRANSIENT_RASTER_BYTES {
        return Err(PaintError::TransientRasterBudgetExceeded {
            required_bytes,
            max_bytes: MAX_TRANSIENT_RASTER_BYTES,
        });
    }
    Ok(())
}

fn capture_bounds(surface: PaintCaptureSurface) -> Result<Rect, PaintError> {
    if !surface.css_width.is_finite()
        || !surface.css_height.is_finite()
        || surface.css_width <= 0.0
        || surface.css_height <= 0.0
    {
        return Err(PaintError::InvalidCaptureSurfaceDimensions {
            width: surface.css_width,
            height: surface.css_height,
        });
    }

    let scale = surface.device_scale;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(PaintError::InvalidCaptureDeviceScale {
            device_scale: scale,
        });
    }

    let width = (f64::from(surface.css_width) * f64::from(scale)).ceil();
    let height = (f64::from(surface.css_height) * f64::from(scale)).ceil();
    Ok(Rect::new(0.0, 0.0, width, height))
}

fn validate_dimensions(surface: PaintCaptureSurface) -> Result<RasterBufferLayout, PaintError> {
    let bounds = capture_bounds(surface)?;
    let (width, height) = (bounds.width(), bounds.height());
    const MAX_DIMENSION: u32 = u16::MAX as u32;
    if width > f64::from(MAX_DIMENSION) || height > f64::from(MAX_DIMENSION) {
        return Err(PaintError::BackendDimensionLimit {
            width,
            height,
            max_dimension: MAX_DIMENSION,
        });
    }

    let width = width as u32;
    let height = height as u32;
    let byte_len = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(PaintError::BufferLengthOverflow { width, height })?;

    Ok(RasterBufferLayout {
        width,
        height,
        byte_len,
    })
}

fn paint_canvas(scene: &mut impl PaintScene, canvas_color: PaintColor, bounds: Rect) {
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        to_backend_color(canvas_color),
        None,
        &bounds,
    );
}

struct RasterPaintResources {
    shadow_image_bytes: usize,
    svg_images: Option<SvgImageRasterCache>,
    remaining_bytes: usize,
}

impl RasterPaintResources {
    fn new(surface_bytes: usize) -> Self {
        Self {
            shadow_image_bytes: shadows::MAX_RASTER_SHADOW_IMAGE_BYTES,
            svg_images: None,
            remaining_bytes: MAX_TRANSIENT_RASTER_BYTES.saturating_sub(surface_bytes),
        }
    }

    fn for_raster(surface_bytes: usize) -> Self {
        Self {
            svg_images: Some(SvgImageRasterCache::default()),
            ..Self::new(surface_bytes)
        }
    }

    fn check_budget(&self, bytes: usize) -> Result<(), PaintError> {
        if bytes > self.remaining_bytes {
            return Err(PaintError::TransientRasterBudgetExceeded {
                required_bytes: (MAX_TRANSIENT_RASTER_BYTES - self.remaining_bytes)
                    .saturating_add(bytes),
                max_bytes: MAX_TRANSIENT_RASTER_BYTES,
            });
        }
        Ok(())
    }
}

fn paint_fragment_stream(
    scene: &mut impl PaintScene,
    snapshot: &PaintSnapshot,
    fragments: &[PaintFragment],
    scale: f64,
    output: Rect,
    resources: &mut RasterPaintResources,
) -> Result<(), PaintError> {
    // Keep the needed source region for each native filter. Unfiltered layers
    // and clips inherit it, and popping a filter restores its parent's region.
    let mut filter_inputs: Vec<(usize, Rect)> = Vec::new();
    let mut layer_depth = 0_usize;
    let mut index = 0usize;
    while index < fragments.len() {
        let fragment = &fragments[index];
        let input = filter_inputs.last().map_or(output, |&(_, input)| input);
        if !matches!(
            fragment,
            PaintFragment::PushLayer { .. }
                | PaintFragment::PushClip { .. }
                | PaintFragment::PopLayer
        ) && let Some(bounds) = damage::fragment_bounds(snapshot, fragment, scale)
            && (bounds.x1 <= input.x0
                || bounds.x0 >= input.x1
                || bounds.y1 <= input.y0
                || bounds.y0 >= input.y1)
        {
            index += 1;
            continue;
        }
        if let PaintFragment::BoxShadow(shadow) = fragment
            && shadows::paint_cached_shadow(
                scene,
                shadow,
                scale,
                filter_inputs.is_empty().then_some(output),
                &mut resources.shadow_image_bytes,
            )
        {
            index += 1;
            continue;
        }
        if let PaintFragment::SvgImage(image) = fragment {
            let rasterized = resources
                .svg_images
                .as_mut()
                .is_some_and(|cache| cache.paint(scene, snapshot, image, scale, input));
            if !rasterized && let Some(svg) = crate::scene::svg_image_snapshot(snapshot, image) {
                paint_fragment_stream(scene, &svg, &svg.fragments, scale, input, resources)?;
            }
            index += 1;
            continue;
        }
        let isolated_filter = match fragment {
            PaintFragment::PushLayer {
                filter: Some(filter),
                ..
            } if is_software_color_filter(filter) => Some(filter),
            _ => None,
        };
        let Some(filter) = isolated_filter else {
            match fragment {
                PaintFragment::PushLayer {
                    filter: Some(filter),
                    transform,
                    ..
                } => {
                    layer_depth += 1;
                    let input =
                        filter_input_bounds(input, filter, device_transform(*transform, scale));
                    filter_inputs.push((layer_depth, input));
                }
                PaintFragment::PushLayer { .. } | PaintFragment::PushClip { .. } => {
                    layer_depth += 1
                }
                PaintFragment::PopLayer => {
                    if filter_inputs
                        .last()
                        .is_some_and(|&(depth, _)| depth == layer_depth)
                    {
                        filter_inputs.pop();
                    }
                    layer_depth -= 1;
                }
                _ => {}
            }
            paint_fragment(scene, snapshot, fragment, scale, output, input)?;
            index += 1;
            continue;
        };

        let end = matching_layer_pop(fragments, index);
        let PaintFragment::PushLayer {
            opacity,
            blend_mode,
            composite,
            clip,
            transform,
            ..
        } = fragment
        else {
            unreachable!("isolated filters are represented by PushLayer")
        };

        let subtree = &fragments[index + 1..end];
        index = end + 1;
        if let PaintFilter::Plane(plane) = filter {
            plane3d::paint_plane(
                scene,
                snapshot,
                subtree,
                plane,
                to_backend_blend_mode(*blend_mode, *composite),
                sanitize_unit(*opacity),
                scale,
                output,
                resources,
            )?;
            continue;
        }
        let transform = device_transform(*transform, scale);
        let clip = to_backend_shape(clip);
        let filtered = if let PaintFilter::SvgGraph(graph) = filter {
            let plan = FilterPlan::new(graph, input, transform)?;
            resources.check_budget(plan.required_bytes)?;
            let clip =
                crate::geometry::to_backend_rect(graph.region()).map(|rect| (rect, transform));
            let source = plan
                .source
                .map(|area| raster_filter_source(snapshot, subtree, scale, area, clip, resources))
                .transpose()?;
            svg_filter::evaluate(graph, plan, source, transform)
        } else {
            // Pointwise color filters only need the layer's visible region.
            let bounds = transform
                .transform_rect_bbox(clip.bounding_box())
                .intersect(input);
            let Some(area) = FilterArea::new(bounds)? else {
                continue;
            };
            let mut image = raster_filter_source(snapshot, subtree, scale, area, None, resources)?;
            apply_software_color_filter(Arc::make_mut(&mut image.rgba).as_mut_slice(), filter);
            Some(image)
        };
        let Some(filtered) = filtered else { continue };

        scene.push_layer(
            to_backend_blend_mode(*blend_mode, *composite),
            sanitize_unit(*opacity),
            transform,
            &clip,
            None,
            None,
        );
        let image = ImageBrush {
            image: ImageData {
                data: Blob::new(filtered.rgba),
                format: ImageFormat::Rgba8,
                alpha_type: ImageAlphaType::Alpha,
                width: filtered.area.layout.width,
                height: filtered.area.layout.height,
            },
            sampler: ImageSampler {
                x_extend: Extend::Pad,
                y_extend: Extend::Pad,
                quality: ImageQuality::Low,
                alpha: 1.0,
            },
        };
        scene.draw_image(image.as_ref(), Affine::translate(filtered.area.origin()));
        scene.pop_layer();
    }
    Ok(())
}

fn raster_filter_source(
    snapshot: &PaintSnapshot,
    fragments: &[PaintFragment],
    scale: f64,
    area: FilterArea,
    clip: Option<(Rect, Affine)>,
    resources: &mut RasterPaintResources,
) -> Result<FilterImage, PaintError> {
    resources.check_budget(area.layout.byte_len)?;
    resources.remaining_bytes -= area.layout.byte_len;
    let translated;
    let fragments = if area.origin() == peniko::kurbo::Vec2::ZERO {
        fragments
    } else {
        let translation = Affine::translate(-area.origin() / scale);
        translated = fragments
            .iter()
            .cloned()
            .map(|mut fragment| {
                translate_fragment(&mut fragment, translation);
                fragment
            })
            .collect::<Vec<_>>();
        &translated
    };
    let mut rgba = Vec::new();
    let mut result = Ok(());
    VelloCpuImageRenderer::new(area.layout.width, area.layout.height).render_to_vec(
        |scene| {
            if let Some((clip, transform)) = clip {
                scene.push_clip_layer(Affine::translate(-area.origin()) * transform, &clip);
            }
            result = paint_fragment_stream(
                scene,
                snapshot,
                fragments,
                scale,
                area.layout.bounds(),
                resources,
            );
            if result.is_err() {
                scene.reset();
            } else if clip.is_some() {
                scene.pop_layer();
            }
        },
        &mut rgba,
    );
    resources.remaining_bytes += area.layout.byte_len;
    result?;
    unpremultiply::<false>(&mut rgba);
    Ok(FilterImage {
        area,
        rgba: Arc::new(rgba),
    })
}

fn matching_layer_pop(fragments: &[PaintFragment], push_index: usize) -> usize {
    let mut depth = 0usize;
    for (index, fragment) in fragments.iter().enumerate().skip(push_index) {
        match fragment {
            PaintFragment::PushLayer { .. } | PaintFragment::PushClip { .. } => depth += 1,
            PaintFragment::PopLayer => {
                depth -= 1;
                if depth == 0 {
                    return index;
                }
            }
            _ => {}
        }
    }
    unreachable!("paint stream validation rejects unclosed layers")
}
