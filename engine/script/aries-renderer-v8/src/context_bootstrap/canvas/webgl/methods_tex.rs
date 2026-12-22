//! Textures, framebuffers, renderbuffers, pixel readback.

use std::ffi::c_void;

use super::call::{Call, Ret, gl};
use super::methods_gl::begin_draw;
use super::state::Kind;
use crate::native_bridge::CanvasImageSize;

const UNSIGNED_BYTE: u32 = 0x1401;
const FLOAT: u32 = 0x1406;
const HALF_FLOAT: u32 = 0x140B;
const HALF_FLOAT_OES: u32 = 0x8D61;
const RGBA: u32 = 0x1908;
const RGB: u32 = 0x1907;
const LUMINANCE: u32 = 0x1909;
const LUMINANCE_ALPHA: u32 = 0x190A;
const ALPHA: u32 = 0x1906;
const RED: u32 = 0x1903;
const RG: u32 = 0x8227;
const DEPTH_STENCIL: u32 = 0x84F9;
const DEPTH24_STENCIL8: u32 = 0x88F0;
const PIXEL_UNPACK_BUFFER: u32 = 0x88EC;

// --- Pixel layout helpers ---------------------------------------------------

/// Bytes per pixel for an uploaded/downloaded `format` + `type`, or `None` for
/// combinations this binding does not size.
fn bytes_per_pixel(format: u32, data_type: u32) -> Option<usize> {
    let components = match format {
        RED | ALPHA | LUMINANCE | 0x1902 | 0x8D94 | 0x1901 | 0x1900 => 1,
        RG | LUMINANCE_ALPHA | 0x8228 => 2,
        RGB | 0x8D98 => 3,
        RGBA | 0x8D99 => 4,
        DEPTH_STENCIL => return Some(4),
        _ => return None,
    };
    let per_component = match data_type {
        0x1400 | UNSIGNED_BYTE => 1,
        0x1402 | 0x1403 | HALF_FLOAT | HALF_FLOAT_OES => 2,
        0x1404 | 0x1405 | FLOAT => 4,
        // Packed types hold a whole pixel in one value.
        0x8033 | 0x8034 | 0x8363 => return Some(2),
        0x8368 | 0x84FA | 0x8C3B | 0x8C3E | 0x8D9F => return Some(4),
        0x8DAD => return Some(8),
        _ => return None,
    };
    Some(components * per_component)
}

fn align_up(value: usize, alignment: usize) -> usize {
    let alignment = alignment.max(1);
    value.div_ceil(alignment) * alignment
}

/// WebGL 1 type and internal-format names that differ from GLES 3.
fn map_type(data_type: u32) -> u32 {
    if data_type == HALF_FLOAT_OES { HALF_FLOAT } else { data_type }
}

/// GLES 3 only accepts sized internal formats for float/half-float uploads and
/// for depth-stencil, while WebGL 1 pages pass the unsized names.
fn map_internal_format(webgl2: bool, internal_format: i32, format: u32, data_type: u32) -> i32 {
    let internal = internal_format as u32;
    if internal == DEPTH_STENCIL {
        return DEPTH24_STENCIL8 as i32;
    }
    if webgl2 && internal != RGBA && internal != RGB {
        return internal_format;
    }
    match (internal, format, map_type(data_type)) {
        (RGBA, RGBA, FLOAT) => 0x8814,
        (RGB, RGB, FLOAT) => 0x8815,
        (RGBA, RGBA, HALF_FLOAT) => 0x881A,
        (RGB, RGB, HALF_FLOAT) => 0x881B,
        _ => internal_format,
    }
}

/// Apply `UNPACK_FLIP_Y_WEBGL` and `UNPACK_PREMULTIPLY_ALPHA_WEBGL` to tightly
/// described pixel rows (`row_bytes` including alignment padding).
fn adjust_rows(
    mut data: Vec<u8>,
    rows: usize,
    row_bytes: usize,
    flip_y: bool,
    premultiply: bool,
    rgba8: bool,
) -> Vec<u8> {
    if flip_y && rows > 1 && row_bytes > 0 && data.len() >= row_bytes * rows {
        for y in 0..rows / 2 {
            let (top, bottom) = data.split_at_mut((rows - 1 - y) * row_bytes);
            top[y * row_bytes..(y + 1) * row_bytes].swap_with_slice(&mut bottom[..row_bytes]);
        }
    }
    if premultiply && rgba8 {
        for pixel in data.chunks_exact_mut(4) {
            let alpha = u32::from(pixel[3]);
            if alpha != 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
                }
            }
        }
    }
    data
}

/// Convert straight RGBA8 to the requested upload `format` + `type`.
fn convert_rgba(rgba: &[u8], format: u32, data_type: u32) -> Option<Vec<u8>> {
    let pixels = rgba.chunks_exact(4);
    let channels: Vec<u8> = match format {
        RGBA => rgba.to_vec(),
        RGB => pixels.flat_map(|p| [p[0], p[1], p[2]]).collect(),
        LUMINANCE_ALPHA => pixels.flat_map(|p| [p[0], p[3]]).collect(),
        LUMINANCE | RED => pixels.map(|p| p[0]).collect(),
        ALPHA => pixels.map(|p| p[3]).collect(),
        RG => pixels.flat_map(|p| [p[0], p[1]]).collect(),
        _ => return None,
    };
    match map_type(data_type) {
        UNSIGNED_BYTE => Some(channels),
        FLOAT => Some(
            channels
                .iter()
                .flat_map(|value| (f32::from(*value) / 255.0).to_ne_bytes())
                .collect(),
        ),
        _ => None,
    }
}

/// Decoded pixels of an image-like argument (`TexImageSource`).
struct SourcePixels {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
}

fn dom_source_pixels(c: &mut Call<'_, '_, '_>, index: i32) -> Option<SourcePixels> {
    let value = c.val(index);
    let object = v8::Local::<v8::Object>::try_from(value).ok()?;
    // ImageData carries its own bytes.
    if let Some(payload) = aries_webapi::image_data::image_data_clone_payload_from_object(c.scope, object) {
        return Some(SourcePixels { rgba: payload.bytes, width: payload.width, height: payload.height });
    }
    let (rgba, width, height) = super::super::image_source_pixels(c.scope, object, CanvasImageSize::NaturalPixels)?;
    Some(SourcePixels { rgba, width, height })
}

/// Run `upload` with unpack state reset to "tightly packed from byte 0",
/// restoring the page's values afterwards. Used for pixels the binding built
/// itself (decoded images), which are always tight.
fn with_tight_unpack(c: &mut Call<'_, '_, '_>, upload: impl FnOnce(&mut Call<'_, '_, '_>)) {
    let saved = [
        (0x0CF5u32, c.st.unpack_alignment),
        (0x0CF2, c.st.unpack_row_length),
        (0x0CF4, c.st.unpack_skip_pixels),
        (0x0CF3, c.st.unpack_skip_rows),
        (0x806D, c.st.unpack_skip_images),
        (0x806E, c.st.unpack_image_height),
    ];
    gl!(c, PixelStorei(0x0CF5, 1));
    for (pname, _) in &saved[1..] {
        gl!(c, PixelStorei(*pname, 0));
    }
    upload(c);
    for (pname, value) in saved {
        gl!(c, PixelStorei(pname, value));
    }
}

/// Decoded source pixels turned into bytes for `format`/`type`, with the
/// page's flip/premultiply flags applied.
fn source_upload_bytes(c: &mut Call<'_, '_, '_>, source: SourcePixels, format: u32, data_type: u32) -> Option<Vec<u8>> {
    let row = source.width as usize * 4;
    let adjusted = adjust_rows(
        source.rgba,
        source.height as usize,
        row,
        c.st.unpack_flip_y,
        c.st.unpack_premultiply,
        true,
    );
    convert_rgba(&adjusted, format, data_type)
}

/// Pixel bytes taken from a typed-array argument, with flip/premultiply
/// applied to the described rectangle when the page asked for them.
fn typed_pixels(
    c: &mut Call<'_, '_, '_>,
    index: i32,
    src_offset_arg: i32,
    width: i32,
    height: i32,
    format: u32,
    data_type: u32,
) -> Option<Vec<u8>> {
    let bytes = c.bytes(index)?;
    let element = bytes.element.max(1);
    let offset = if c.argc() > src_offset_arg { c.f64(src_offset_arg).max(0.0) as usize * element } else { 0 };
    if offset > bytes.data.len() {
        return None;
    }
    let mut data = bytes.data[offset..].to_vec();
    if (c.st.unpack_flip_y || c.st.unpack_premultiply) && width > 0 && height > 0
        && let Some(pixel) = bytes_per_pixel(format, data_type)
    {
        let row_pixels = if c.st.unpack_row_length > 0 { c.st.unpack_row_length as usize } else { width as usize };
        let row_bytes = align_up(row_pixels * pixel, c.st.unpack_alignment as usize);
        let rgba8 = format == RGBA && map_type(data_type) == UNSIGNED_BYTE;
        let (flip, premultiply) = (c.st.unpack_flip_y, c.st.unpack_premultiply);
        data = adjust_rows(data, height as usize, row_bytes, flip, premultiply, rgba8);
    }
    Some(data)
}

/// What a texture-upload data argument turned out to be.
enum Upload {
    /// No data: allocate storage only.
    None,
    /// Offset into the bound PIXEL_UNPACK_BUFFER.
    Offset(usize),
    Bytes(Vec<u8>),
    /// Image source: pixels already converted for the requested format.
    Source { bytes: Vec<u8>, width: u32, height: u32 },
    Failed,
}

fn read_upload(
    c: &mut Call<'_, '_, '_>,
    index: i32,
    src_offset_arg: i32,
    width: i32,
    height: i32,
    format: u32,
    data_type: u32,
) -> Upload {
    let value = c.val(index);
    if value.is_null_or_undefined() {
        return Upload::None;
    }
    if value.is_number() {
        return Upload::Offset(c.f64(index).max(0.0) as usize);
    }
    if value.is_array_buffer_view() || value.is_array_buffer() {
        return match typed_pixels(c, index, src_offset_arg, width, height, format, data_type) {
            Some(bytes) => Upload::Bytes(bytes),
            None => Upload::Failed,
        };
    }
    match dom_source_pixels(c, index) {
        Some(source) => {
            let (width, height) = (source.width, source.height);
            match source_upload_bytes(c, source, format, data_type) {
                Some(bytes) => Upload::Source { bytes, width, height },
                None => Upload::Failed,
            }
        }
        None => Upload::Failed,
    }
}

// --- texImage / texSubImage -------------------------------------------------

pub(super) fn tex_image_2d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let level = c.i32(1);
    let internal = c.i32(2);
    let webgl2 = c.st.webgl2;
    if c.argc() <= 6 {
        // texImage2D(target, level, internalformat, format, type, source)
        let (format, data_type) = (c.u32(3), c.u32(4));
        let upload = read_upload(c, 5, 99, 0, 0, format, data_type);
        let Upload::Source { bytes, width, height } = upload else {
            c.gl_error_invalid_value();
            return Ret::Undefined;
        };
        let internal = map_internal_format(webgl2, internal, format, data_type);
        let data_type = map_type(data_type);
        with_tight_unpack(c, |c| {
            gl!(
                c,
                TexImage2D(target, level, internal, width as i32, height as i32, 0, format, data_type, bytes.as_ptr().cast())
            );
        });
        return Ret::Undefined;
    }
    let (width, height, border) = (c.i32(3), c.i32(4), c.i32(5));
    let (format, data_type) = (c.u32(6), c.u32(7));
    let upload = read_upload(c, 8, 9, width, height, format, data_type);
    let internal = map_internal_format(webgl2, internal, format, data_type);
    let data_type = map_type(data_type);
    match upload {
        Upload::None => {
            gl!(c, TexImage2D(target, level, internal, width, height, border, format, data_type, std::ptr::null()));
        }
        Upload::Offset(offset) => {
            gl!(c, TexImage2D(target, level, internal, width, height, border, format, data_type, offset as *const c_void));
        }
        Upload::Bytes(bytes) => {
            gl!(c, TexImage2D(target, level, internal, width, height, border, format, data_type, bytes.as_ptr().cast()));
        }
        Upload::Source { bytes, width: source_width, height: source_height } => {
            with_tight_unpack(c, |c| {
                gl!(
                    c,
                    TexImage2D(
                        target, level, internal, source_width as i32, source_height as i32, border, format,
                        data_type, bytes.as_ptr().cast()
                    )
                );
            });
        }
        Upload::Failed => c.gl_error_invalid_value(),
    }
    Ret::Undefined
}

pub(super) fn tex_sub_image_2d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let level = c.i32(1);
    let (x, y) = (c.i32(2), c.i32(3));
    if c.argc() <= 7 {
        // texSubImage2D(target, level, x, y, format, type, source)
        let (format, data_type) = (c.u32(4), c.u32(5));
        let upload = read_upload(c, 6, 99, 0, 0, format, data_type);
        let Upload::Source { bytes, width, height } = upload else {
            c.gl_error_invalid_value();
            return Ret::Undefined;
        };
        let data_type = map_type(data_type);
        with_tight_unpack(c, |c| {
            gl!(
                c,
                TexSubImage2D(target, level, x, y, width as i32, height as i32, format, data_type, bytes.as_ptr().cast())
            );
        });
        return Ret::Undefined;
    }
    let (width, height) = (c.i32(4), c.i32(5));
    let (format, data_type) = (c.u32(6), c.u32(7));
    let upload = read_upload(c, 8, 9, width, height, format, data_type);
    let data_type = map_type(data_type);
    match upload {
        Upload::Offset(offset) => {
            gl!(c, TexSubImage2D(target, level, x, y, width, height, format, data_type, offset as *const c_void));
        }
        Upload::Bytes(bytes) => {
            gl!(c, TexSubImage2D(target, level, x, y, width, height, format, data_type, bytes.as_ptr().cast()));
        }
        Upload::Source { bytes, width: source_width, height: source_height } => {
            with_tight_unpack(c, |c| {
                gl!(
                    c,
                    TexSubImage2D(
                        target, level, x, y, source_width as i32, source_height as i32, format, data_type,
                        bytes.as_ptr().cast()
                    )
                );
            });
        }
        Upload::None | Upload::Failed => c.gl_error_invalid_value(),
    }
    Ret::Undefined
}

pub(super) fn tex_image_3d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let level = c.i32(1);
    let internal = c.i32(2);
    let (width, height, depth, border) = (c.i32(3), c.i32(4), c.i32(5), c.i32(6));
    let (format, data_type) = (c.u32(7), c.u32(8));
    let upload = read_upload(c, 9, 10, width, height, format, data_type);
    let data_type = map_type(data_type);
    let pointer: *const c_void = match &upload {
        Upload::None => std::ptr::null(),
        Upload::Offset(offset) => *offset as *const c_void,
        Upload::Bytes(bytes) | Upload::Source { bytes, .. } => bytes.as_ptr().cast(),
        Upload::Failed => {
            c.gl_error_invalid_value();
            return Ret::Undefined;
        }
    };
    if matches!(upload, Upload::Source { .. }) {
        with_tight_unpack(c, |c| {
            gl!(c, TexImage3D(target, level, internal, width, height, depth, border, format, data_type, pointer));
        });
    } else {
        gl!(c, TexImage3D(target, level, internal, width, height, depth, border, format, data_type, pointer));
    }
    Ret::Undefined
}

pub(super) fn tex_sub_image_3d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let level = c.i32(1);
    let (x, y, z) = (c.i32(2), c.i32(3), c.i32(4));
    let (width, height, depth) = (c.i32(5), c.i32(6), c.i32(7));
    let (format, data_type) = (c.u32(8), c.u32(9));
    let upload = read_upload(c, 10, 11, width, height, format, data_type);
    let data_type = map_type(data_type);
    let pointer: *const c_void = match &upload {
        Upload::Offset(offset) => *offset as *const c_void,
        Upload::Bytes(bytes) | Upload::Source { bytes, .. } => bytes.as_ptr().cast(),
        Upload::None | Upload::Failed => {
            c.gl_error_invalid_value();
            return Ret::Undefined;
        }
    };
    if matches!(upload, Upload::Source { .. }) {
        with_tight_unpack(c, |c| {
            gl!(c, TexSubImage3D(target, level, x, y, z, width, height, depth, format, data_type, pointer));
        });
    } else {
        gl!(c, TexSubImage3D(target, level, x, y, z, width, height, depth, format, data_type, pointer));
    }
    Ret::Undefined
}

pub(super) fn tex_storage_2d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, levels, internal, width, height) = (c.u32(0), c.i32(1), c.u32(2), c.i32(3), c.i32(4));
    gl!(c, TexStorage2D(target, levels, internal, width, height));
    Ret::Undefined
}

pub(super) fn tex_storage_3d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, levels, internal) = (c.u32(0), c.i32(1), c.u32(2));
    let (width, height, depth) = (c.i32(3), c.i32(4), c.i32(5));
    gl!(c, TexStorage3D(target, levels, internal, width, height, depth));
    Ret::Undefined
}

pub(super) fn compressed_tex_image_2d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let level = c.i32(1);
    let internal = c.u32(2);
    let (width, height, border) = (c.i32(3), c.i32(4), c.i32(5));
    let Some(bytes) = c.bytes(6) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    gl!(
        c,
        CompressedTexImage2D(target, level, internal, width, height, border, bytes.data.len() as i32, bytes.data.as_ptr().cast())
    );
    Ret::Undefined
}

pub(super) fn compressed_tex_sub_image_2d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let level = c.i32(1);
    let (x, y, width, height) = (c.i32(2), c.i32(3), c.i32(4), c.i32(5));
    let format = c.u32(6);
    let Some(bytes) = c.bytes(7) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    gl!(
        c,
        CompressedTexSubImage2D(target, level, x, y, width, height, format, bytes.data.len() as i32, bytes.data.as_ptr().cast())
    );
    Ret::Undefined
}

// --- Renderbuffers and framebuffers ----------------------------------------

pub(super) fn renderbuffer_storage<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let mut format = c.u32(1);
    let (width, height) = (c.i32(2), c.i32(3));
    if format == DEPTH_STENCIL {
        format = DEPTH24_STENCIL8;
    }
    gl!(c, RenderbufferStorage(target, format, width, height));
    Ret::Undefined
}

pub(super) fn renderbuffer_storage_multisample<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let samples = c.i32(1);
    let mut format = c.u32(2);
    let (width, height) = (c.i32(3), c.i32(4));
    if format == DEPTH_STENCIL {
        format = DEPTH24_STENCIL8;
    }
    gl!(c, RenderbufferStorageMultisample(target, samples, format, width, height));
    Ret::Undefined
}

/// Does `target` currently refer to the canvas drawing buffer?
fn target_is_default(c: &Call<'_, '_, '_>, target: u32) -> bool {
    match target {
        0x8CA8 => c.st.read_fb == 0,
        0x8CA9 => c.st.draw_fb == 0,
        _ => c.st.draw_fb == 0,
    }
}

pub(super) fn bind_framebuffer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let Some(name) = c.handle(1, Kind::Framebuffer) else {
        return Ret::Undefined;
    };
    let gl_name = if name == 0 { c.st.ctx.default_framebuffer() } else { name };
    gl!(c, BindFramebuffer(target, gl_name));
    match target {
        0x8CA8 => c.st.read_fb = name,
        0x8CA9 => c.st.draw_fb = name,
        0x8D40 => {
            c.st.read_fb = name;
            c.st.draw_fb = name;
        }
        _ => {}
    }
    Ret::Undefined
}

pub(super) fn framebuffer_texture_2d<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, attachment, texture_target) = (c.u32(0), c.u32(1), c.u32(2));
    let Some(texture) = c.handle(3, Kind::Texture) else {
        return Ret::Undefined;
    };
    let level = c.i32(4);
    if target_is_default(c, target) {
        c.gl_error_invalid_operation();
        return Ret::Undefined;
    }
    gl!(c, FramebufferTexture2D(target, attachment, texture_target, texture, level));
    Ret::Undefined
}

pub(super) fn framebuffer_renderbuffer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, attachment, renderbuffer_target) = (c.u32(0), c.u32(1), c.u32(2));
    let Some(renderbuffer) = c.handle(3, Kind::Renderbuffer) else {
        return Ret::Undefined;
    };
    if target_is_default(c, target) {
        c.gl_error_invalid_operation();
        return Ret::Undefined;
    }
    gl!(c, FramebufferRenderbuffer(target, attachment, renderbuffer_target, renderbuffer));
    Ret::Undefined
}

pub(super) fn framebuffer_texture_layer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, attachment) = (c.u32(0), c.u32(1));
    let Some(texture) = c.handle(2, Kind::Texture) else {
        return Ret::Undefined;
    };
    let (level, layer) = (c.i32(3), c.i32(4));
    if target_is_default(c, target) {
        c.gl_error_invalid_operation();
        return Ret::Undefined;
    }
    gl!(c, FramebufferTextureLayer(target, attachment, texture, level, layer));
    Ret::Undefined
}

pub(super) fn check_framebuffer_status<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    if target_is_default(c, target) {
        return Ret::Uint(0x8CD5);
    }
    Ret::Uint(gl!(c, CheckFramebufferStatus(target)))
}

pub(super) fn get_framebuffer_attachment_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, mut attachment, pname) = (c.u32(0), c.u32(1), c.u32(2));
    if target_is_default(c, target) {
        attachment = match attachment {
            0x0405 | 0x1800 => 0x8CE0,
            0x1801 => 0x8D00,
            0x1802 => 0x8D20,
            other => other,
        };
    }
    // The attached object is returned as the page's own handle object.
    if pname == 0x8CD1 {
        let mut object_type = 0i32;
        gl!(c, GetFramebufferAttachmentParameteriv(target, attachment, 0x8CD0, &mut object_type));
        let mut name = 0i32;
        gl!(c, GetFramebufferAttachmentParameteriv(target, attachment, pname, &mut name));
        return match object_type as u32 {
            0x1702 => c.find_handle(Kind::Texture, name as u32),
            0x8D41 => c.find_handle(Kind::Renderbuffer, name as u32),
            _ => Ret::Null,
        };
    }
    let mut value = 0i32;
    gl!(c, GetFramebufferAttachmentParameteriv(target, attachment, pname, &mut value));
    Ret::Int(value)
}

pub(super) fn blit_framebuffer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (sx0, sy0, sx1, sy1) = (c.i32(0), c.i32(1), c.i32(2), c.i32(3));
    let (dx0, dy0, dx1, dy1) = (c.i32(4), c.i32(5), c.i32(6), c.i32(7));
    let (mask, filter) = (c.u32(8), c.u32(9));
    begin_draw(c);
    gl!(c, BlitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter));
    Ret::Undefined
}

pub(super) fn invalidate_framebuffer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let Some(mut attachments) = c.u32s(1) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    if target_is_default(c, target) {
        for attachment in &mut attachments {
            *attachment = match *attachment {
                0x1800 | 0x0405 => 0x8CE0,
                0x1801 => 0x8D00,
                0x1802 => 0x8D20,
                other => other,
            };
        }
    }
    gl!(c, InvalidateFramebuffer(target, attachments.len() as i32, attachments.as_ptr()));
    Ret::Undefined
}

pub(super) fn read_buffer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let mut source = c.u32(0);
    if c.st.read_fb == 0 && source == 0x0405 {
        source = 0x8CE0;
    }
    gl!(c, ReadBuffer(source));
    Ret::Undefined
}

pub(super) fn draw_buffers<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(mut buffers) = c.u32s(0) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    if c.st.draw_fb == 0 {
        for buffer in &mut buffers {
            if *buffer == 0x0405 {
                *buffer = 0x8CE0;
            }
        }
    }
    gl!(c, DrawBuffers(buffers.len() as i32, buffers.as_ptr()));
    Ret::Undefined
}

// --- readPixels ---------------------------------------------------------

pub(super) fn read_pixels<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (x, y, width, height) = (c.i32(0), c.i32(1), c.i32(2), c.i32(3));
    let (format, data_type) = (c.u32(4), c.u32(5));
    if width < 0 || height < 0 {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    }
    let data_type = map_type(data_type);
    // The canvas drawing buffer may be multisampled: resolve it first.
    let default_read = c.st.read_fb == 0;
    if default_read {
        let source = c.st.ctx.resolve_for_read();
        gl!(c, BindFramebuffer(0x8CA8, source));
    }
    let value = c.val(6);
    let result = if value.is_number() {
        // PIXEL_PACK_BUFFER bound: the argument is a byte offset.
        let offset = c.f64(6).max(0.0) as usize;
        gl!(c, ReadPixels(x, y, width, height, format, data_type, offset as *mut c_void));
        true
    } else if value.is_array_buffer_view() {
        let Some(pixel) = bytes_per_pixel(format, data_type) else {
            c.gl_error_invalid_enum();
            return restore_read(c, default_read);
        };
        let mut alignment = 0i32;
        gl!(c, GetIntegerv(0x0D05, &mut alignment));
        let row = align_up(width as usize * pixel, alignment.max(1) as usize);
        let total = if height == 0 { 0 } else { row * (height as usize - 1) + width as usize * pixel };
        let element = c.bytes(6).map_or(1, |bytes| bytes.element.max(1));
        let destination_offset = if c.argc() > 7 { c.f64(7).max(0.0) as usize * element } else { 0 };
        if destination_offset.saturating_add(total) > c.view_byte_length(6) {
            c.gl_error_invalid_operation();
            return restore_read(c, default_read);
        }
        let mut buffer = vec![0u8; total];
        gl!(c, ReadPixels(x, y, width, height, format, data_type, buffer.as_mut_ptr().cast()));
        c.write_into_view(6, destination_offset, &buffer)
    } else {
        c.gl_error_invalid_value();
        false
    };
    let _ = result;
    restore_read(c, default_read)
}

fn restore_read<'s>(c: &mut Call<'_, 's, '_>, default_read: bool) -> Ret<'s> {
    if default_read {
        let fbo = c.st.ctx.default_framebuffer();
        gl!(c, BindFramebuffer(0x8CA8, fbo));
    }
    Ret::Undefined
}

// Keep the constant referenced for readers searching for the unpack target.
#[allow(dead_code)]
const _UNPACK_BUFFER: u32 = PIXEL_UNPACK_BUFFER;
