// SPDX-License-Identifier: MIT OR Apache-2.0
//
// Narrowly adapted from DioxusLabs/blitz commit
// d788124ab881f9bb537cb452ec1d837604a374a8:
// - examples/screenshot.rs
// - packages/blitz-paint/src/render.rs
// - crates/anyrender_svg (parsed SVG tree execution)
// The source project is licensed MIT OR Apache-2.0.

//! Raster images and native SVG scenes with shared destination geometry.

use crate::geometry::device_transform;
use anyrender::PaintScene;
use aries_layout::{
    LayoutTransform2D, PaintColor, PaintImage, PaintImageSampling, PaintSnapshot, PaintSvgImage,
    svg::SvgPaintScene,
};
use peniko::kurbo::Affine;
use peniko::kurbo::Rect;
use peniko::{
    Blob, Extend, ImageAlphaType, ImageBrush, ImageData, ImageFormat, ImageQuality, ImageSampler,
};

pub(super) fn paint_image(
    scene: &mut impl PaintScene,
    snapshot: &PaintSnapshot,
    image: &PaintImage,
    scale: f64,
) {
    let Some(resource) = snapshot.image(image.image) else {
        return;
    };
    let Some(destination) = snapshot.pixel_grid().snap_rect(image.destination) else {
        return;
    };
    if resource.image.width == 0 || resource.image.height == 0 {
        return;
    }
    // Strong downscales (a 1600px logo drawn 150px wide) alias badly with
    // bilinear sampling, so draw from a pre-shrunk copy (a mipmap level)
    // that is still at least as large as the destination in device pixels.
    let device = device_transform(image.transform, scale);
    let [a, b, c, d, _, _] = device.as_coeffs();
    let device_width = f64::from(destination.width) * a.hypot(b);
    let device_height = f64::from(destination.height) * c.hypot(d);
    let source = if matches!(image.sampling, PaintImageSampling::Linear) {
        mipmap::level_for(&resource.image, device_width, device_height)
    } else {
        resource.image.clone()
    };
    let brush = raster_brush(&source, image.sampling, Extend::Pad, Extend::Pad);
    let image_to_destination =
        Affine::translate((f64::from(destination.x), f64::from(destination.y)))
            * Affine::scale_non_uniform(
                f64::from(destination.width) / f64::from(source.width),
                f64::from(destination.height) / f64::from(source.height),
            );
    scene.draw_image(
        brush.as_ref(),
        device_transform(image.transform, scale) * image_to_destination,
    );
}

pub(crate) fn raster_brush(
    image: &std::sync::Arc<aries_image::RgbaImage>,
    sampling: PaintImageSampling,
    x_extend: Extend,
    y_extend: Extend,
) -> ImageBrush {
    ImageBrush {
        image: ImageData {
            data: Blob::new(image.clone()),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: image.width,
            height: image.height,
        },
        sampler: ImageSampler {
            x_extend,
            y_extend,
            quality: match sampling {
                PaintImageSampling::Nearest => ImageQuality::Low,
                PaintImageSampling::Linear => ImageQuality::Medium,
            },
            alpha: 1.0,
        },
    }
}

pub(crate) fn svg_image_snapshot(
    snapshot: &PaintSnapshot,
    image: &PaintSvgImage,
) -> Option<PaintSnapshot> {
    let (source, transform) = positioned_svg_image(snapshot, image)?;
    Some(svg_scene_snapshot(snapshot, source, transform))
}

pub(crate) fn positioned_svg_image<'a>(
    snapshot: &'a PaintSnapshot,
    image: &PaintSvgImage,
) -> Option<(&'a std::sync::Arc<SvgPaintScene>, LayoutTransform2D)> {
    let source = &snapshot.svg_image(image.image)?.image;
    let destination = snapshot.pixel_grid().snap_rect(image.destination)?;
    let size = source.size();
    if size.width <= 0.0 || size.height <= 0.0 {
        return None;
    }
    let transform = image
        .transform
        .concatenate(LayoutTransform2D::translation(destination.x, destination.y))
        .concatenate(LayoutTransform2D::scale(
            f64::from(destination.width) / f64::from(size.width),
            f64::from(destination.height) / f64::from(size.height),
        ));
    Some((source, transform))
}

pub(crate) fn svg_scene_snapshot(
    snapshot: &PaintSnapshot,
    svg: &SvgPaintScene,
    transform: LayoutTransform2D,
) -> PaintSnapshot {
    let mut image = PaintSnapshot::new(snapshot.viewport, PaintColor::TRANSPARENT);
    svg.paint_image(&mut image, transform);
    image
}

pub(super) fn paint_svg_image(
    scene: &mut impl PaintScene,
    snapshot: &PaintSnapshot,
    image: &PaintSvgImage,
    scale: f64,
    output: Rect,
    input: Rect,
) -> Result<(), crate::PaintError> {
    if let Some(image) = svg_image_snapshot(snapshot, image) {
        paint_svg_snapshot(scene, &image, scale, output, input)?;
    }
    Ok(())
}

pub(super) fn paint_svg_snapshot(
    scene: &mut impl PaintScene,
    image: &PaintSnapshot,
    scale: f64,
    output: Rect,
    input: Rect,
) -> Result<(), crate::PaintError> {
    for fragment in &image.fragments {
        super::paint_fragment(scene, image, fragment, scale, output, input)?;
    }
    Ok(())
}

/// Half-size copies of large images, made once and reused across frames.
mod mipmap {
    use aries_image::RgbaImage;
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::{Arc, Weak};

    /// Total bytes the cache may hold before it starts over.
    const BUDGET: usize = 96 * 1024 * 1024;

    struct Entry {
        source: Weak<RgbaImage>,
        levels: Vec<Arc<RgbaImage>>,
        /// Value of the cache's use counter when this entry was last asked for.
        used: u64,
    }

    /// Entries, bytes held, and a counter that orders entries by last use.
    static CACHE: Mutex<Option<(HashMap<usize, Entry>, usize, u64)>> = Mutex::new(None);

    /// The smallest level that is still at least `width` x `height`.
    pub(crate) fn level_for(image: &Arc<RgbaImage>, width: f64, height: f64) -> Arc<RgbaImage> {
        let ratio = (f64::from(image.width) / width.max(1.0))
            .min(f64::from(image.height) / height.max(1.0));
        if !ratio.is_finite() || ratio < 2.0 || image.width < 4 || image.height < 4 {
            return image.clone();
        }
        let wanted = (ratio.log2().floor() as usize).min(12);
        let key = Arc::as_ptr(image) as usize;
        let mut guard = CACHE.lock();
        let (cache, bytes, clock) = guard.get_or_insert_with(|| (HashMap::new(), 0, 0));
        *clock += 1;
        let entry = cache.entry(key).or_insert_with(|| Entry {
            source: Arc::downgrade(image),
            levels: Vec::new(),
            used: 0,
        });
        entry.used = *clock;
        if !entry.source.ptr_eq(&Arc::downgrade(image)) {
            // A new image reuses the address of a freed one: the old levels
            // leave the cache, so they leave the byte count too.
            *bytes = bytes.saturating_sub(entry.levels.iter().map(|level| level.rgba.len()).sum());
            *entry = Entry {
                source: Arc::downgrade(image),
                levels: Vec::new(),
                used: *clock,
            };
        }
        while entry.levels.len() < wanted {
            let previous = entry.levels.last().unwrap_or(image);
            let Some(half) = halve(previous) else {
                break;
            };
            *bytes += half.rgba.len();
            entry.levels.push(Arc::new(half));
        }
        let chosen = entry
            .levels
            .get(wanted.min(entry.levels.len()).saturating_sub(1))
            .cloned()
            .unwrap_or_else(|| image.clone());
        if *bytes > BUDGET {
            cache.retain(|_, entry| entry.source.strong_count() > 0);
            *bytes = cache
                .values()
                .flat_map(|entry| &entry.levels)
                .map(|level| level.rgba.len())
                .sum();
            // Still over: drop the least recently used entries until the
            // cache is at half its budget, instead of starting over (a
            // full clear made every on-screen image rebuild its levels in
            // the same frame).
            if *bytes > BUDGET {
                let mut order: Vec<(u64, usize)> = cache
                    .iter()
                    .map(|(&key, entry)| (entry.used, key))
                    .collect();
                order.sort_unstable();
                for (_, victim) in order {
                    if *bytes <= BUDGET / 2 {
                        break;
                    }
                    // The entry just built for this call stays.
                    if victim == key {
                        continue;
                    }
                    if let Some(removed) = cache.remove(&victim) {
                        *bytes = bytes
                            .saturating_sub(removed.levels.iter().map(|level| level.rgba.len()).sum());
                    }
                }
            }
        }
        chosen
    }

    /// 2x2 box filter weighted by alpha, so transparent pixels do not
    /// darken the edges of what remains.
    fn halve(image: &RgbaImage) -> Option<RgbaImage> {
        let (width, height) = (image.width as usize, image.height as usize);
        let (half_width, half_height) = ((width / 2).max(1), (height / 2).max(1));
        let mut out = vec![0_u8; half_width * half_height * 4];
        for y in 0..half_height {
            for x in 0..half_width {
                let mut sum = [0_u32; 4];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let sx = (x * 2 + dx).min(width - 1);
                    let sy = (y * 2 + dy).min(height - 1);
                    let i = (sy * width + sx) * 4;
                    let alpha = u32::from(image.rgba[i + 3]);
                    for channel in 0..3 {
                        sum[channel] += u32::from(image.rgba[i + channel]) * alpha;
                    }
                    sum[3] += alpha;
                }
                let o = (y * half_width + x) * 4;
                if sum[3] > 0 {
                    for channel in 0..3 {
                        out[o + channel] = ((sum[channel] + sum[3] / 2) / sum[3]) as u8;
                    }
                }
                out[o + 3] = ((sum[3] + 2) / 4) as u8;
            }
        }
        RgbaImage::try_new(half_width as u32, half_height as u32, out).ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn picks_a_level_at_least_as_large_as_the_destination() {
            let image = Arc::new(RgbaImage::try_new(1600, 320, vec![255; 1600 * 320 * 4]).unwrap());
            let level = level_for(&image, 150.0, 30.0);
            assert_eq!((level.width, level.height), (200, 40));
            assert_eq!(level.rgba[3], 255);
            let same = level_for(&image, 1000.0, 200.0);
            assert_eq!(same.width, 1600);
        }
    }
}
