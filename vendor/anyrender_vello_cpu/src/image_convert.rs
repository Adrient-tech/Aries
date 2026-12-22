//! Converts peniko images to premultiplied pixmaps once and keeps the result.
//!
//! Without a cache every draw of an image converts every pixel again, and a
//! page that draws one image into several screen strips converts it several
//! times per frame. The cache here is keyed by where the pixel data lives
//! (address, length, size, format) and is checked against a weak handle to
//! the data, so an entry never outlives or aliases the image it describes.
//! Total size is bounded and the least recently used entries leave first.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use peniko::{ImageAlphaType, ImageData, ImageFormat, WeakBlob};
use vello_cpu::{ImageSource, Pixmap};

/// Most bytes of converted pixels the cache keeps.
const BUDGET_BYTES: usize = 128 * 1024 * 1024;
/// Images larger than this are converted for the draw but not kept.
const MAX_ENTRY_BYTES: usize = BUDGET_BYTES / 2;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    address: usize,
    len: usize,
    width: u32,
    height: u32,
    format: u8,
    alpha_type: u8,
}

struct Entry {
    /// Keeps the source allocation (not its pixels) reserved, so the address
    /// in the key cannot be reused by another image while this entry exists,
    /// and tells us when the source is gone.
    source_alive: WeakBlob<u8>,
    converted: ImageSource,
    bytes: usize,
    last_used: u64,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
}

impl Cache {
    fn remove(&mut self, key: &Key) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes = self.bytes.saturating_sub(entry.bytes);
        }
    }

    fn drop_dead(&mut self) {
        let dead: Vec<Key> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.source_alive.upgrade().is_none())
            .map(|(key, _)| *key)
            .collect();
        for key in dead {
            self.remove(&key);
        }
    }

    fn make_room(&mut self, needed: usize) {
        if self.bytes + needed <= BUDGET_BYTES {
            return;
        }
        self.drop_dead();
        while self.bytes + needed > BUDGET_BYTES {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key)
            else {
                break;
            };
            self.remove(&oldest);
        }
    }
}

fn cache() -> MutexGuard<'static, Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE
        .get_or_init(|| Mutex::new(Cache::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Bytes of converted pixels currently held by the cache.
pub fn image_cache_bytes() -> usize {
    cache().bytes
}

/// Drops every cached conversion (for example on a memory-pressure signal).
pub fn clear_image_cache() {
    let mut cache = cache();
    cache.entries.clear();
    cache.bytes = 0;
}

/// Returns the premultiplied form of `image`, converting it only when no
/// live conversion of the same pixel data exists.
pub(crate) fn convert_cached(image: &ImageData) -> ImageSource {
    let bytes = (image.width as usize)
        .saturating_mul(image.height as usize)
        .saturating_mul(4);
    if bytes == 0 || bytes > MAX_ENTRY_BYTES {
        return convert(image);
    }
    let pixels = image.data.data();
    let key = Key {
        address: pixels.as_ptr() as usize,
        len: pixels.len(),
        width: image.width,
        height: image.height,
        format: image.format as u8,
        alpha_type: image.alpha_type as u8,
    };
    {
        let mut cache = cache();
        cache.clock += 1;
        let now = cache.clock;
        let stale = match cache.entries.get_mut(&key) {
            Some(entry) if entry.source_alive.upgrade().is_some() => {
                entry.last_used = now;
                return entry.converted.clone();
            }
            Some(_) => true,
            None => false,
        };
        if stale {
            cache.remove(&key);
        }
    }
    // Convert outside the lock so other strips are not held up.
    let converted = convert(image);
    let mut cache = cache();
    cache.clock += 1;
    let now = cache.clock;
    if cache.entries.contains_key(&key) {
        // Another thread converted the same image first; keep its entry.
        return converted;
    }
    cache.make_room(bytes);
    cache.bytes += bytes;
    cache.entries.insert(
        key,
        Entry {
            source_alive: image.data.downgrade(),
            converted: converted.clone(),
            bytes,
            last_used: now,
        },
    );
    converted
}

/// Converts to a premultiplied RGBA pixmap. Inputs the fast path does not
/// cover (huge or inconsistent sizes, future formats) go through the
/// reference conversion so behaviour stays identical.
fn convert(image: &ImageData) -> ImageSource {
    let (Ok(width), Ok(height)) = (u16::try_from(image.width), u16::try_from(image.height)) else {
        return ImageSource::from_peniko_image_data(image);
    };
    let swap_red_blue = match image.format {
        ImageFormat::Rgba8 => false,
        ImageFormat::Bgra8 => true,
        _ => return ImageSource::from_peniko_image_data(image),
    };
    let source = image.data.data();
    let mut pixmap = Pixmap::new(width, height);
    let target = pixmap.data_as_u8_slice_mut();
    if source.len() != target.len() {
        return ImageSource::from_peniko_image_data(image);
    }
    let premultiply = image.alpha_type != ImageAlphaType::AlphaPremultiplied;
    let transparent = match (swap_red_blue, premultiply) {
        (false, false) => convert_pixels::<false, false>(source, target),
        (false, true) => convert_pixels::<false, true>(source, target),
        (true, false) => convert_pixels::<true, false>(source, target),
        (true, true) => convert_pixels::<true, true>(source, target),
    };
    pixmap.set_may_have_transparency(transparent);
    ImageSource::Pixmap(std::sync::Arc::new(pixmap))
}

/// Exact `value * alpha / 255` (rounded down) without a division, so the
/// loop below compiles to wide integer vector instructions.
#[inline(always)]
fn scale_by_alpha(value: u8, alpha: u8) -> u8 {
    let product = u16::from(value) * u16::from(alpha);
    ((product + 1 + (product >> 8)) >> 8) as u8
}

/// Writes premultiplied RGBA to `target`; returns whether any pixel is not
/// fully opaque. The loop body has no branches and no divisions, and it
/// works on whole pixels, so the compiler vectorizes it without any
/// platform-specific code.
fn convert_pixels<const SWAP_RED_BLUE: bool, const PREMULTIPLY: bool>(
    source: &[u8],
    target: &mut [u8],
) -> bool {
    let mut lowest_alpha = 255_u8;
    let (source, _) = source.as_chunks::<4>();
    let (target, _) = target.as_chunks_mut::<4>();
    for (from, to) in source.iter().zip(target.iter_mut()) {
        let (red, green, blue) = if SWAP_RED_BLUE {
            (from[2], from[1], from[0])
        } else {
            (from[0], from[1], from[2])
        };
        let alpha = from[3];
        lowest_alpha = lowest_alpha.min(alpha);
        *to = if PREMULTIPLY {
            [
                scale_by_alpha(red, alpha),
                scale_by_alpha(green, alpha),
                scale_by_alpha(blue, alpha),
                alpha,
            ]
        } else {
            [red, green, blue, alpha]
        };
    }
    lowest_alpha != 255
}

#[cfg(test)]
mod tests {
    use super::*;
    use peniko::Blob;
    use std::sync::Arc;

    fn image(pixels: Vec<u8>, width: u32, height: u32, format: ImageFormat) -> ImageData {
        ImageData {
            data: Blob::new(Arc::new(pixels)),
            format,
            alpha_type: ImageAlphaType::Alpha,
            width,
            height,
        }
    }

    #[test]
    fn scale_by_alpha_matches_division() {
        for value in 0..=255_u16 {
            for alpha in 0..=255_u16 {
                assert_eq!(
                    u16::from(scale_by_alpha(value as u8, alpha as u8)),
                    value * alpha / 255
                );
            }
        }
    }

    #[test]
    fn matches_reference_conversion() {
        let mut pixels = Vec::new();
        for i in 0..64_u32 {
            pixels.extend([(i * 3) as u8, (i * 5) as u8, (i * 7) as u8, (i * 4) as u8]);
        }
        for format in [ImageFormat::Rgba8, ImageFormat::Bgra8] {
            let image = image(pixels.clone(), 8, 8, format);
            let (ImageSource::Pixmap(fast), ImageSource::Pixmap(reference)) =
                (convert(&image), ImageSource::from_peniko_image_data(&image))
            else {
                panic!("expected pixmaps");
            };
            assert_eq!(fast.data(), reference.data());
            assert_eq!(fast.may_have_transparency(), reference.may_have_transparency());
        }
    }

    #[test]
    fn same_pixels_are_converted_once() {
        let image = image(vec![200; 4 * 4 * 4], 4, 4, ImageFormat::Rgba8);
        let (ImageSource::Pixmap(first), ImageSource::Pixmap(second)) =
            (convert_cached(&image), convert_cached(&image.clone()))
        else {
            panic!("expected pixmaps");
        };
        assert!(Arc::ptr_eq(&first, &second));
    }
}
