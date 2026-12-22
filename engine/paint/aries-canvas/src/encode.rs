use aries_web_mime::{
    MimeSniffingContext, data_url_body_and_computed_mime_type, is_image_mime_essence,
    is_svg_image_mime_essence,
};

use crate::types::byte_len;

pub fn encode_data_url(bytes: &[u8], width: u32, height: u32) -> Option<String> {
    if width == 0 || height == 0 {
        return Some("data:,".to_owned());
    }
    if byte_len(width, height)? != bytes.len() {
        return None;
    }
    let png_bytes = aries_image::encode_png_rgba8(width, height, bytes)
        .ok()?
        .bytes;
    Some(data_url("image/png", png_bytes))
}

pub fn encode_jpeg_data_url(
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    quality: Option<f64>,
) -> Option<String> {
    if width == 0 || height == 0 {
        return Some("data:,".to_owned());
    }
    encode_jpeg_rgba8(bytes, width, height, quality).map(|bytes| data_url("image/jpeg", bytes))
}

pub fn encode_jpeg_rgba8(
    mut bytes: Vec<u8>,
    width: u32,
    height: u32,
    quality: Option<f64>,
) -> Option<Vec<u8>> {
    let quality = quality
        .filter(|quality| (0.0..=1.0).contains(quality))
        .map(|quality| (quality * 100.0).round() as u8)
        .unwrap_or(92);
    // JPEG has no alpha channel. Composite onto opaque black before encoding.
    // The stored pixels are the unpremultiplied form of the premultiplied bitmap; recover the
    // premultiplied values exactly and drop alpha.
    if byte_len(width, height)? != bytes.len() {
        return None;
    }
    for pixel in bytes.as_chunks_mut::<4>().0 {
        *pixel = crate::premul::premultiply_pixel(*pixel);
        pixel[3] = 255;
    }
    let image = aries_image::RgbaImage::try_new(width, height, bytes).ok()?;
    aries_image::encode_jpeg(&image, quality)
        .ok()
        .map(|jpeg| jpeg.bytes)
}

/// Default `toDataURL`/`toBlob` WebP quality when none (or an out-of-range one) is given.
pub const DEFAULT_WEBP_QUALITY: f64 = 0.80;

/// WebP like the reference engine: quality 1.0 encodes losslessly, any other quality in
/// `0..1` encodes lossy at `quality * 100`, and missing or invalid quality uses 0.80.
/// Pixels are straight (unpremultiplied) RGBA.
pub fn encode_webp_rgba8(
    bytes: &[u8],
    width: u32,
    height: u32,
    quality: Option<f64>,
) -> Option<Vec<u8>> {
    if byte_len(width, height)? != bytes.len() {
        return None;
    }
    let quality = quality
        .filter(|q| (0.0..=1.0).contains(q))
        .unwrap_or(DEFAULT_WEBP_QUALITY);
    if quality >= 1.0 {
        let mut out = Vec::new();
        image_webp::WebPEncoder::new(&mut out)
            .encode(bytes, width, height, image_webp::ColorType::Rgba8)
            .ok()?;
        return Some(out);
    }
    let encoder = webp::Encoder::from_rgba(bytes, width, height);
    let encoded = encoder.encode_simple(false, (quality * 100.0) as f32).ok()?;
    Some(encoded.to_vec())
}

pub fn encode_webp_data_url(
    bytes: &[u8],
    width: u32,
    height: u32,
    quality: Option<f64>,
) -> Option<String> {
    if width == 0 || height == 0 {
        return Some("data:,".to_owned());
    }
    encode_webp_rgba8(bytes, width, height, quality).map(|webp| data_url("image/webp", webp))
}

fn data_url(mime_type: &str, encoded: Vec<u8>) -> String {
    let mut data_url = format!("data:{mime_type};base64,");
    base64::Engine::encode_string(
        &base64::engine::general_purpose::STANDARD,
        encoded,
        &mut data_url,
    );
    data_url
}

pub fn data_image_intrinsic_dimensions(src: &str) -> Option<(u32, u32)> {
    let (bytes, computed_mime_type) =
        data_url_body_and_computed_mime_type(src, MimeSniffingContext::Image)?;
    image_intrinsic_dimensions_from_bytes(&bytes, &computed_mime_type)
}

pub fn image_intrinsic_dimensions_from_bytes(
    bytes: &[u8],
    computed_mime_type: &str,
) -> Option<(u32, u32)> {
    if !is_image_mime_essence(computed_mime_type) {
        return None;
    }
    if is_svg_image_mime_essence(computed_mime_type) {
        return aries_image::probe_svg_image(bytes)
            .ok()?
            .concrete_dimensions();
    }
    Some(
        aries_image::probe_raster_image(bytes)
            .ok()?
            .presentation_dimensions(),
    )
}

pub fn data_image_rgba8_pixels(src: &str) -> Option<(Vec<u8>, u32, u32)> {
    let image = decode_raster_data_url(src)?.image;
    Some((image.rgba, image.width, image.height))
}

pub fn decode_raster_data_url(src: &str) -> Option<aries_image::DecodedRasterImage> {
    let (bytes, computed_mime_type) =
        data_url_body_and_computed_mime_type(src, MimeSniffingContext::Image)?;
    if !is_image_mime_essence(&computed_mime_type) || is_svg_image_mime_essence(&computed_mime_type)
    {
        return None;
    }
    aries_image::decode_raster_image(&bytes).ok()
}

pub fn image_dimensions_from_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    aries_image::raster_image_dimensions(bytes).ok()
}
