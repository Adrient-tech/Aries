//! CSS 3D planes: exact perspective drawing of one flattened layer.
//!
//! The layer's content is painted in pre-warp surface coordinates. An affine
//! plane re-transforms the fragments themselves, which is exact. A projective
//! plane is rendered once into an image (at a higher resolution when the
//! projection magnifies it) and resampled per destination pixel through the
//! inverse homography with a divide by `w` ([`projective`]): perspective
//! correct, filtered for minification, anti-aliased at the plane's edges, and
//! limited to the part in front of the viewer. The warped pixels are then drawn
//! at an integer offset, so the backend's affine-only image brushes never
//! resample them.
//!
//! Planes are always painted by the CPU renderer: a layer with a filter makes
//! the page raster skip the GPU path, so this is the only perspective path.

use anyrender::PaintScene;
use aries_layout::{PaintFragment, PaintPlane, PaintSnapshot};
use peniko::kurbo::{Affine, BezPath, Point, Rect, Shape};
use peniko::{
    BlendMode, Blob, Extend, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality,
    ImageSampler,
};

use super::svg_filter::FilterArea;
use super::{RasterPaintResources, paint_fragment_stream, raster_filter_source};
use crate::PaintError;
use crate::geometry::translate_fragment;

#[path = "plane3d/projective.rs"]
mod projective;

use projective::{Mat3, Texture, Warp};

/// Largest oversampling used to keep a magnified plane sharp.
const MAX_SUPERSAMPLE: u32 = 4;
/// Largest oversampled source image, in bytes.
const MAX_SUPERSAMPLED_BYTES: usize = 96 * 1024 * 1024;
/// Source pixels kept around the needed region for filtering.
const FILTER_MARGIN_PX: f64 = 3.0;

/// Whether the plane's box has `backface-visibility: hidden`.
///
/// Hook: `PaintPlane` has no such field yet. Layout must add
/// `hides_backface: bool` (set from `style::hides_backface`) and this function
/// must return it. Until then layout's own centre-based test applies.
fn plane_hides_backface(plane: &PaintPlane) -> bool {
    plane.hides_backface
}

/// Twice the signed area of the plane's content polygon on screen. The corners
/// run top-left, top-right, bottom-right, bottom-left in the box's own frame,
/// so a positive value (y down) means the front face points at the viewer.
fn polygon_signed_area(polygon: &[[f64; 3]; 4]) -> f64 {
    (0..4)
        .map(|i| {
            let (a, b) = (polygon[i], polygon[(i + 1) % 4]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum()
}

/// Whether the plane shows its back face to the viewer.
fn is_back_facing(plane: &PaintPlane) -> bool {
    polygon_signed_area(&plane.polygon) < 0.0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_plane(
    scene: &mut impl PaintScene,
    snapshot: &PaintSnapshot,
    subtree: &[PaintFragment],
    plane: &PaintPlane,
    blend: BlendMode,
    opacity: f32,
    scale: f64,
    output: Rect,
    resources: &mut RasterPaintResources,
) -> Result<(), PaintError> {
    if !plane.is_finite() || opacity <= 0.0 {
        return Ok(());
    }
    if plane_hides_backface(plane) && is_back_facing(plane) {
        return Ok(());
    }
    // Region left after depth-sort splits, in device pixels.
    let Some(region) = half_plane_region(output, &plane.half_planes, scale) else {
        return Ok(());
    };
    let visible = output.intersect(region.bounding_box());
    scene.push_layer(blend, opacity, Affine::IDENTITY, &region, None, None);
    let result = if plane.is_affine() {
        paint_affine(scene, snapshot, subtree, plane, scale, output, resources)
    } else {
        paint_projective(scene, snapshot, subtree, plane, scale, visible, resources)
    };
    scene.pop_layer();
    result
}

/// Re-transforms the content by the exact affine map.
fn paint_affine(
    scene: &mut impl PaintScene,
    snapshot: &PaintSnapshot,
    subtree: &[PaintFragment],
    plane: &PaintPlane,
    scale: f64,
    output: Rect,
    resources: &mut RasterPaintResources,
) -> Result<(), PaintError> {
    let affine = Affine::new(plane.affine());
    if affine == Affine::IDENTITY {
        return paint_fragment_stream(scene, snapshot, subtree, scale, output, resources);
    }
    let fragments: Vec<PaintFragment> = subtree
        .iter()
        .cloned()
        .map(|mut fragment| {
            translate_fragment(&mut fragment, affine);
            fragment
        })
        .collect();
    paint_fragment_stream(scene, snapshot, &fragments, scale, output, resources)
}

/// Device-pixel homography `D = S * H * S^-1`, `S = scale(scale)`.
fn device_homography(plane: &PaintPlane, scale: f64) -> Mat3 {
    let h = plane.homography;
    [
        h[0],
        h[1],
        h[2] * scale,
        h[3],
        h[4],
        h[5] * scale,
        h[6] / scale,
        h[7] / scale,
        h[8],
    ]
}

/// Draws a perspective plane pixel by pixel. `visible` is the device-pixel
/// area that can receive output (the output rectangle and the depth-sort
/// region).
fn paint_projective(
    scene: &mut impl PaintScene,
    snapshot: &PaintSnapshot,
    subtree: &[PaintFragment],
    plane: &PaintPlane,
    scale: f64,
    visible: Rect,
    resources: &mut RasterPaintResources,
) -> Result<(), PaintError> {
    let h = device_homography(plane, scale);
    let source = Rect::new(
        f64::from(plane.source.x) * scale,
        f64::from(plane.source.y) * scale,
        f64::from(plane.source.x + plane.source.width) * scale,
        f64::from(plane.source.y + plane.source.height) * scale,
    );
    let Some(dest) = projective::visible_dest_bounds(&h, source, visible) else {
        return Ok(());
    };
    let Some(footprints) = projective::probe_footprints(&h, source, dest) else {
        return Ok(());
    };
    // Only the part of the source that lands in the visible window is drawn.
    let margin = FILTER_MARGIN_PX + footprints.max_axis.min(32.0);
    let Some(crop) = projective::source_needed(&h, source, dest.as_rect().inflate(1.0, 1.0), margin)
    else {
        return Ok(());
    };

    // Render at the largest oversampling the budget allows.
    let mut factor = projective::supersample_factor(footprints, MAX_SUPERSAMPLE);
    let needs_mips = footprints.max_axis > 1.0;
    let area = loop {
        let k = f64::from(factor);
        let scaled = Rect::new(crop.x0 * k, crop.y0 * k, crop.x1 * k, crop.y1 * k);
        match FilterArea::new(scaled) {
            Ok(Some(area)) => {
                let bytes = area.layout.byte_len;
                let total = bytes + bytes / 3 + dest.byte_len();
                if factor == 1
                    || (bytes <= MAX_SUPERSAMPLED_BYTES && total <= resources.remaining_bytes)
                {
                    break area;
                }
            }
            Ok(None) => return Ok(()),
            Err(error) if factor == 1 => return Err(error),
            Err(_) => {}
        }
        factor -= 1;
    };
    let k = f64::from(factor);
    let width = area.layout.width as usize;
    let height = area.layout.height as usize;
    let pyramid = if needs_mips {
        Texture::pyramid_bytes_estimate(width, height)
    } else {
        0
    };
    let held = area.layout.byte_len + pyramid + dest.byte_len();
    resources.check_budget(held)?;
    let image = raster_filter_source(snapshot, subtree, scale * k, area, None, resources)?;

    // Texture pixels -> surface device pixels -> destination device pixels.
    let origin = area.origin();
    let to_surface: Mat3 = [1.0 / k, 0.0, origin.x / k, 0.0, 1.0 / k, origin.y / k, 0.0, 0.0, 1.0];
    let forward = projective::mat3_mul(&h, &to_surface);
    let content = Rect::new(
        source.x0 * k - origin.x,
        source.y0 * k - origin.y,
        source.x1 * k - origin.x,
        source.y1 * k - origin.y,
    );

    resources.check_budget(held)?;
    resources.remaining_bytes -= held;
    let pixels = {
        let texture = Texture::new(image.rgba, width, height, needs_mips);
        Warp::new(&texture, forward, content).map(|warp| warp.render(dest))
    };
    resources.remaining_bytes += held;
    let Some(pixels) = pixels else {
        return Ok(());
    };

    let brush = ImageBrush {
        image: ImageData {
            data: Blob::new(std::sync::Arc::new(pixels)),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::AlphaPremultiplied,
            width: dest.width,
            height: dest.height,
        },
        sampler: ImageSampler {
            x_extend: Extend::Pad,
            y_extend: Extend::Pad,
            quality: ImageQuality::Low,
            alpha: 1.0,
        },
    };
    // An integer offset: the backend copies the warped pixels one to one.
    scene.draw_image(
        brush.as_ref(),
        Affine::translate((dest.x as f64, dest.y as f64)),
    );
    Ok(())
}

/// `output` clipped by `a * x + b * y + c >= 0` half-planes given in CSS
/// pixels, as a device-pixel convex polygon.
fn half_plane_region(output: Rect, half_planes: &[[f64; 3]], scale: f64) -> Option<BezPath> {
    let mut polygon = vec![
        Point::new(output.x0, output.y0),
        Point::new(output.x1, output.y0),
        Point::new(output.x1, output.y1),
        Point::new(output.x0, output.y1),
    ];
    for &[a, b, c] in half_planes {
        // Device coordinates are CSS pixels times `scale`.
        let side = |p: Point| a * p.x + b * p.y + c * scale;
        let mut next = Vec::with_capacity(polygon.len() + 1);
        for (index, &current) in polygon.iter().enumerate() {
            let following = polygon[(index + 1) % polygon.len()];
            let (sc, sf) = (side(current), side(following));
            if sc >= 0.0 {
                next.push(current);
            }
            if (sc >= 0.0) != (sf >= 0.0) {
                let t = sc / (sc - sf);
                next.push(current + (following - current) * t);
            }
        }
        polygon = next;
        if polygon.len() < 3 {
            return None;
        }
    }
    let mut path = BezPath::new();
    for (index, point) in polygon.iter().enumerate() {
        if index == 0 {
            path.move_to(*point);
        } else {
            path.line_to(*point);
        }
    }
    path.close_path();
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_planes_clip_the_output() {
        let output = Rect::new(0.0, 0.0, 100.0, 100.0);
        // x >= 50
        let region = half_plane_region(output, &[[1.0, 0.0, -50.0]], 1.0).unwrap();
        let bounds = region.bounding_box();
        assert!((bounds.x0 - 50.0).abs() < 1e-9);
        assert!(half_plane_region(output, &[[1.0, 0.0, -500.0]], 1.0).is_none());
    }

    #[test]
    fn device_homography_matches_scaled_surface_mapping() {
        let h = [1.0, 0.0, 10.0, 0.0, 1.0, 20.0, 0.002, 0.0, 1.0];
        let plane = PaintPlane {
            homography: h,
            source: aries_layout::PaintRect { x: 0.0, y: 0.0, width: 100.0, height: 100.0 },
            half_planes: Vec::new(),
            context: None,
            context_root: false,
            polygon: [[0.0; 3]; 4],
            hides_backface: false,
        };
        let scale = 2.0;
        let d = device_homography(&plane, scale);
        // Mapping a CSS point and scaling equals mapping the scaled point.
        let css = plane.map(30.0, 40.0).unwrap();
        let device = projective::project(&d, Point::new(60.0, 80.0)).unwrap();
        assert!((device.x - css.0 * scale).abs() < 1e-9);
        assert!((device.y - css.1 * scale).abs() < 1e-9);
    }

    #[test]
    fn mirrored_polygon_is_back_facing() {
        let front = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]];
        let mirrored = [front[1], front[0], front[3], front[2]];
        assert!(polygon_signed_area(&front) > 0.0);
        assert!(polygon_signed_area(&mirrored) < 0.0);
    }
}
