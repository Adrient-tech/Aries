//! Buffers, textures, texture views and samplers.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
};

use crate::{
    adapter::{DeviceEntry, label_of, this_device},
    convert::{
        parse_address_mode, parse_aspect, parse_compare, parse_filter_mode, parse_mipmap_filter,
        parse_texture_dimension, parse_texture_format, parse_view_dimension, texture_format_name,
        texture_dimension_name,
    },
    ctx::{Ctx, Out, array_items, prop, prop_bool, prop_enum, prop_f64, prop_u32, set_number, set_string},
};

// --- Buffers -----------------------------------------------------------------

/// A mapped sub-range handed to the page as an `ArrayBuffer`.
pub(crate) struct Region {
    offset: u64,
    size: u64,
    store: v8::SharedRef<v8::BackingStore>,
}

pub(crate) enum MapState {
    Unmapped,
    Pending,
    Mapped {
        write: bool,
        start: u64,
        len: u64,
        regions: Vec<Region>,
    },
}

pub(crate) struct BufferEntry {
    pub(crate) buffer: wgpu::Buffer,
    pub(crate) device: Rc<DeviceEntry>,
    pub(crate) size: u64,
    pub(crate) state: RefCell<MapState>,
}

pub(crate) fn device_create_buffer<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("createBuffer() expects a GPUBufferDescriptor.");
    };
    let Some(size) = prop_f64(c.scope, descriptor, "size") else {
        return c.throw_type("GPUBufferDescriptor.size is required.");
    };
    let Some(usage) = prop_u32(c.scope, descriptor, "usage") else {
        return c.throw_type("GPUBufferDescriptor.usage is required.");
    };
    let mapped = prop_bool(c.scope, descriptor, "mappedAtCreation").unwrap_or(false);
    let label = label_of(c, Some(descriptor));
    let size_bytes = size.max(0.0) as u64;
    let buffer = device.device.create_buffer(&wgpu::BufferDescriptor {
        label: label.as_deref(),
        size: size_bytes,
        usage: wgpu::BufferUsages::from_bits_truncate(usage),
        mapped_at_creation: mapped,
    });
    let state = if mapped {
        MapState::Mapped { write: true, start: 0, len: size_bytes, regions: Vec::new() }
    } else {
        MapState::Unmapped
    };
    let Some(object) = c.wrap(
        "GPUBuffer",
        label,
        BufferEntry { buffer, device, size: size_bytes, state: RefCell::new(state) },
    ) else {
        return Out::Fail;
    };
    set_number(c.scope, object, "size", size);
    set_number(c.scope, object, "usage", f64::from(usage));
    if let Some(name) = v8::String::new(c.scope, "mapState") {
        let _ = object.set_accessor(c.scope, name.into(), map_state_getter);
    }
    Out::Value(object.into())
}

fn map_state_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _name: v8::Local<'s, v8::Name>,
    args: v8::PropertyCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let holder = args.holder();
    let state = crate::ctx::object_id(scope, holder)
        .and_then(crate::store::get::<BufferEntry>)
        .map(|entry| match &*entry.state.borrow() {
            MapState::Unmapped => "unmapped",
            MapState::Pending => "pending",
            MapState::Mapped { .. } => "mapped",
        })
        .unwrap_or("unmapped");
    if let Some(text) = v8::String::new(scope, state) {
        rv.set(text.into());
    }
}

pub(crate) fn buffer_map_async<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.entry::<BufferEntry>() else {
        return Out::Fail;
    };
    let mode = c.uint(0);
    let offset = if c.arg(1).is_undefined() { 0 } else { c.number(1).max(0.0) as u64 };
    let size = if c.arg(2).is_undefined() {
        buffer.size.saturating_sub(offset)
    } else {
        c.number(2).max(0.0) as u64
    };
    let map_mode = match mode {
        1 => wgpu::MapMode::Read,
        2 => wgpu::MapMode::Write,
        _ => return c.rejected("OperationError", "Invalid map mode."),
    };
    if !matches!(&*buffer.state.borrow(), MapState::Unmapped) {
        return c.rejected("OperationError", "The buffer is already mapped or being mapped.");
    }
    let end = offset.checked_add(size).filter(|end| *end <= buffer.size);
    if end.is_none() || size == 0 || offset % 8 != 0 || size % 4 != 0 {
        return c.rejected("OperationError", "Invalid map range.");
    }
    *buffer.state.borrow_mut() = MapState::Pending;
    let result = Arc::new(Mutex::new(None));
    let slot = result.clone();
    buffer.buffer.slice(offset..offset + size).map_async(map_mode, move |outcome| {
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(outcome.is_ok());
        }
    });
    // Wait for the map to complete. Pages `await` the promise, so blocking the
    // script thread here only delays work the page is already waiting for.
    buffer.device.wait_idle();
    let mapped = result.lock().ok().and_then(|slot| *slot).unwrap_or(false);
    if mapped {
        *buffer.state.borrow_mut() = MapState::Mapped {
            write: matches!(map_mode, wgpu::MapMode::Write),
            start: offset,
            len: size,
            regions: Vec::new(),
        };
        let undefined = v8::undefined(c.scope).into();
        c.resolved(undefined)
    } else {
        *buffer.state.borrow_mut() = MapState::Unmapped;
        c.rejected("OperationError", "Mapping the buffer failed.")
    }
}

pub(crate) fn buffer_get_mapped_range<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.entry::<BufferEntry>() else {
        return Out::Fail;
    };
    let offset = if c.arg(0).is_undefined() { 0 } else { c.number(0).max(0.0) as u64 };
    let (write, start, len) = match &*buffer.state.borrow() {
        MapState::Mapped { write, start, len, .. } => (*write, *start, *len),
        _ => {
            aries_v8_util::throw_dom_exception(c.scope, "OperationError", "The buffer is not mapped.");
            return Out::Fail;
        }
    };
    let end_of_range = start + len;
    let size = if c.arg(1).is_undefined() {
        end_of_range.saturating_sub(offset)
    } else {
        c.number(1).max(0.0) as u64
    };
    let valid = offset >= start
        && offset.checked_add(size).is_some_and(|end| end <= end_of_range)
        && offset % 8 == 0
        && size % 4 == 0;
    if !valid {
        aries_v8_util::throw_dom_exception(c.scope, "OperationError", "Invalid mapped range.");
        return Out::Fail;
    }
    // A read mapping starts from the buffer contents; a write mapping from zeros.
    let data = if write || size == 0 {
        vec![0u8; size as usize]
    } else {
        buffer.buffer.slice(offset..offset + size).get_mapped_range().to_vec()
    };
    let shared = v8::ArrayBuffer::new_backing_store_from_vec(data).make_shared();
    let array_buffer = v8::ArrayBuffer::with_backing_store(c.scope, &shared);
    if size > 0
        && let MapState::Mapped { regions, .. } = &mut *buffer.state.borrow_mut()
    {
        regions.push(Region { offset, size, store: shared });
    }
    Out::Value(array_buffer.into())
}

pub(crate) fn buffer_unmap<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.entry::<BufferEntry>() else {
        return Out::Fail;
    };
    let state = std::mem::replace(&mut *buffer.state.borrow_mut(), MapState::Unmapped);
    if let MapState::Mapped { write, regions, .. } = state {
        if write {
            // Copy what the page wrote into the real mapped memory.
            for region in &regions {
                let data: Vec<u8> = region.store.iter().map(Cell::get).collect();
                let mut view = buffer
                    .buffer
                    .slice(region.offset..region.offset + region.size)
                    .get_mapped_range_mut();
                view.copy_from_slice(&data);
            }
        }
        buffer.buffer.unmap();
    }
    Out::Undefined
}

pub(crate) fn buffer_destroy<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.entry::<BufferEntry>() else {
        return Out::Fail;
    };
    *buffer.state.borrow_mut() = MapState::Unmapped;
    buffer.buffer.destroy();
    Out::Undefined
}

// --- Textures ----------------------------------------------------------------

pub(crate) struct TextureEntry {
    pub(crate) texture: wgpu::Texture,
    pub(crate) device: Rc<DeviceEntry>,
}

pub(crate) struct TextureViewEntry {
    pub(crate) view: wgpu::TextureView,
}

pub(crate) struct SamplerEntry {
    pub(crate) sampler: wgpu::Sampler,
}

/// `GPUExtent3D`: a sequence `[w, h?, d?]` or a dictionary.
pub(crate) fn extent<'s>(c: &mut Ctx<'_, 's, '_>, value: v8::Local<'s, v8::Value>) -> Option<wgpu::Extent3d> {
    if let Some(items) = array_items(c.scope, value) {
        let mut numbers = [1u32, 1, 1];
        for (slot, item) in numbers.iter_mut().zip(items) {
            *slot = item.uint32_value(c.scope).unwrap_or(1);
        }
        return Some(wgpu::Extent3d {
            width: numbers[0],
            height: numbers[1],
            depth_or_array_layers: numbers[2],
        });
    }
    let Ok(object) = v8::Local::<v8::Object>::try_from(value) else {
        c.throw_type("Expected a GPUExtent3D.");
        return None;
    };
    let Some(width) = prop_u32(c.scope, object, "width") else {
        c.throw_type("GPUExtent3D.width is required.");
        return None;
    };
    Some(wgpu::Extent3d {
        width,
        height: prop_u32(c.scope, object, "height").unwrap_or(1),
        depth_or_array_layers: prop_u32(c.scope, object, "depthOrArrayLayers").unwrap_or(1),
    })
}

fn origin<'s>(c: &mut Ctx<'_, 's, '_>, value: Option<v8::Local<'s, v8::Value>>) -> wgpu::Origin3d {
    let mut numbers = [0u32; 3];
    if let Some(value) = value {
        if let Some(items) = array_items(c.scope, value) {
            for (slot, item) in numbers.iter_mut().zip(items) {
                *slot = item.uint32_value(c.scope).unwrap_or(0);
            }
        } else if let Ok(object) = v8::Local::<v8::Object>::try_from(value) {
            numbers[0] = prop_u32(c.scope, object, "x").unwrap_or(0);
            numbers[1] = prop_u32(c.scope, object, "y").unwrap_or(0);
            numbers[2] = prop_u32(c.scope, object, "z").unwrap_or(0);
        }
    }
    wgpu::Origin3d { x: numbers[0], y: numbers[1], z: numbers[2] }
}

pub(crate) fn device_create_texture<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("createTexture() expects a GPUTextureDescriptor.");
    };
    let Some(size_value) = prop(c.scope, descriptor, "size") else {
        return c.throw_type("GPUTextureDescriptor.size is required.");
    };
    let Some(size) = extent(c, size_value) else {
        return Out::Fail;
    };
    let Ok(Some(format)) = prop_enum(c.scope, descriptor, "format", parse_texture_format, "GPUTextureFormat") else {
        return c.throw_type("GPUTextureDescriptor.format is required.");
    };
    let Ok(dimension) = prop_enum(c.scope, descriptor, "dimension", parse_texture_dimension, "GPUTextureDimension")
    else {
        return Out::Fail;
    };
    let dimension = dimension.unwrap_or(wgpu::TextureDimension::D2);
    let Some(usage) = prop_u32(c.scope, descriptor, "usage") else {
        return c.throw_type("GPUTextureDescriptor.usage is required.");
    };
    let mip_level_count = prop_u32(c.scope, descriptor, "mipLevelCount").unwrap_or(1);
    let sample_count = prop_u32(c.scope, descriptor, "sampleCount").unwrap_or(1);
    let mut view_formats = Vec::new();
    if let Some(list) = prop(c.scope, descriptor, "viewFormats")
        && let Some(items) = array_items(c.scope, list)
    {
        for item in items {
            let name = item
                .to_string(c.scope)
                .map(|text| text.to_rust_string_lossy(c.scope))
                .unwrap_or_default();
            if let Some(format) = parse_texture_format(&name) {
                view_formats.push(format);
            }
        }
    }
    let label = label_of(c, Some(descriptor));
    let texture = device.device.create_texture(&wgpu::TextureDescriptor {
        label: label.as_deref(),
        size,
        mip_level_count,
        sample_count,
        dimension,
        format,
        usage: wgpu::TextureUsages::from_bits_truncate(usage),
        view_formats: &view_formats,
    });
    match wrap_texture(c, texture, device, label) {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

/// Create the script object for a texture, with the read-only attributes the
/// WebGPU interface exposes.
pub(crate) fn wrap_texture<'s>(
    c: &mut Ctx<'_, 's, '_>,
    texture: wgpu::Texture,
    device: Rc<DeviceEntry>,
    label: Option<String>,
) -> Option<v8::Local<'s, v8::Object>> {
    let size = texture.size();
    let (mips, samples) = (texture.mip_level_count(), texture.sample_count());
    let (dimension, format, usage) = (texture.dimension(), texture.format(), texture.usage());
    let object = c.wrap("GPUTexture", label, TextureEntry { texture, device })?;
    set_number(c.scope, object, "width", f64::from(size.width));
    set_number(c.scope, object, "height", f64::from(size.height));
    set_number(c.scope, object, "depthOrArrayLayers", f64::from(size.depth_or_array_layers));
    set_number(c.scope, object, "mipLevelCount", f64::from(mips));
    set_number(c.scope, object, "sampleCount", f64::from(samples));
    set_string(c.scope, object, "dimension", texture_dimension_name(dimension));
    set_string(c.scope, object, "format", texture_format_name(format));
    set_number(c.scope, object, "usage", f64::from(usage.bits()));
    Some(object)
}

pub(crate) fn texture_create_view<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(texture) = c.entry::<TextureEntry>() else {
        return Out::Fail;
    };
    let Ok(descriptor) = c.dictionary(0) else {
        return Out::Fail;
    };
    let mut view = wgpu::TextureViewDescriptor::default();
    let mut label = None;
    if let Some(descriptor) = descriptor {
        label = label_of(c, Some(descriptor));
        let Ok(format) = prop_enum(c.scope, descriptor, "format", parse_texture_format, "GPUTextureFormat") else {
            return Out::Fail;
        };
        view.format = format;
        let Ok(dimension) = prop_enum(c.scope, descriptor, "dimension", parse_view_dimension, "GPUTextureViewDimension")
        else {
            return Out::Fail;
        };
        view.dimension = dimension;
        let Ok(aspect) = prop_enum(c.scope, descriptor, "aspect", parse_aspect, "GPUTextureAspect") else {
            return Out::Fail;
        };
        view.aspect = aspect.unwrap_or(wgpu::TextureAspect::All);
        view.base_mip_level = prop_u32(c.scope, descriptor, "baseMipLevel").unwrap_or(0);
        view.mip_level_count = prop_u32(c.scope, descriptor, "mipLevelCount");
        view.base_array_layer = prop_u32(c.scope, descriptor, "baseArrayLayer").unwrap_or(0);
        view.array_layer_count = prop_u32(c.scope, descriptor, "arrayLayerCount");
        view.usage = prop_u32(c.scope, descriptor, "usage").map(wgpu::TextureUsages::from_bits_truncate);
    }
    view.label = label.as_deref();
    let view = texture.texture.create_view(&view);
    match c.wrap("GPUTextureView", label, TextureViewEntry { view }) {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

pub(crate) fn texture_destroy<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(texture) = c.entry::<TextureEntry>() else {
        return Out::Fail;
    };
    texture.texture.destroy();
    Out::Undefined
}

pub(crate) fn device_create_sampler<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(descriptor) = c.dictionary(0) else {
        return Out::Fail;
    };
    let mut sampler = wgpu::SamplerDescriptor::default();
    let mut label = None;
    if let Some(descriptor) = descriptor {
        label = label_of(c, Some(descriptor));
        for (name, target) in [
            ("addressModeU", 0usize),
            ("addressModeV", 1),
            ("addressModeW", 2),
        ] {
            let Ok(mode) = prop_enum(c.scope, descriptor, name, parse_address_mode, "GPUAddressMode") else {
                return Out::Fail;
            };
            if let Some(mode) = mode {
                match target {
                    0 => sampler.address_mode_u = mode,
                    1 => sampler.address_mode_v = mode,
                    _ => sampler.address_mode_w = mode,
                }
            }
        }
        if let Ok(Some(filter)) = prop_enum(c.scope, descriptor, "magFilter", parse_filter_mode, "GPUFilterMode") {
            sampler.mag_filter = filter;
        }
        if let Ok(Some(filter)) = prop_enum(c.scope, descriptor, "minFilter", parse_filter_mode, "GPUFilterMode") {
            sampler.min_filter = filter;
        }
        if let Ok(Some(filter)) =
            prop_enum(c.scope, descriptor, "mipmapFilter", parse_mipmap_filter, "GPUMipmapFilterMode")
        {
            sampler.mipmap_filter = filter;
        }
        if let Some(value) = prop_f64(c.scope, descriptor, "lodMinClamp") {
            sampler.lod_min_clamp = value as f32;
        }
        if let Some(value) = prop_f64(c.scope, descriptor, "lodMaxClamp") {
            sampler.lod_max_clamp = value as f32;
        }
        if let Ok(Some(compare)) = prop_enum(c.scope, descriptor, "compare", parse_compare, "GPUCompareFunction") {
            sampler.compare = Some(compare);
        }
        if let Some(value) = prop_u32(c.scope, descriptor, "maxAnisotropy") {
            sampler.anisotropy_clamp = value.clamp(1, 16) as u16;
        }
    }
    sampler.label = label.as_deref();
    let sampler = device.device.create_sampler(&sampler);
    match c.wrap("GPUSampler", label, SamplerEntry { sampler }) {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

// --- Copy descriptors shared by the queue and command encoders --------------

pub(crate) struct TextureCopy {
    pub(crate) texture: Rc<TextureEntry>,
    pub(crate) mip_level: u32,
    pub(crate) origin: wgpu::Origin3d,
    pub(crate) aspect: wgpu::TextureAspect,
}

impl TextureCopy {
    pub(crate) fn as_wgpu(&self) -> wgpu::TexelCopyTextureInfo<'_> {
        wgpu::TexelCopyTextureInfo {
            texture: &self.texture.texture,
            mip_level: self.mip_level,
            origin: self.origin,
            aspect: self.aspect,
        }
    }
}

/// Read a `GPUTexelCopyTextureInfo`.
pub(crate) fn texture_copy<'s>(c: &mut Ctx<'_, 's, '_>, info: v8::Local<'s, v8::Object>) -> Option<TextureCopy> {
    let Some(texture_value) = prop(c.scope, info, "texture") else {
        c.throw_type("GPUTexelCopyTextureInfo.texture is required.");
        return None;
    };
    let Some(texture) = crate::ctx::entry_of::<TextureEntry>(c.scope, texture_value) else {
        c.throw_type("GPUTexelCopyTextureInfo.texture is not a GPUTexture.");
        return None;
    };
    let mip_level = prop_u32(c.scope, info, "mipLevel").unwrap_or(0);
    let origin_value = prop(c.scope, info, "origin");
    let origin = origin(c, origin_value);
    let aspect = prop_enum(c.scope, info, "aspect", parse_aspect, "GPUTextureAspect")
        .ok()?
        .unwrap_or(wgpu::TextureAspect::All);
    Some(TextureCopy { texture, mip_level, origin, aspect })
}

pub(crate) fn buffer_layout<'s>(c: &mut Ctx<'_, 's, '_>, info: v8::Local<'s, v8::Object>) -> wgpu::TexelCopyBufferLayout {
    wgpu::TexelCopyBufferLayout {
        offset: prop_f64(c.scope, info, "offset").unwrap_or(0.0).max(0.0) as u64,
        bytes_per_row: prop_u32(c.scope, info, "bytesPerRow"),
        rows_per_image: prop_u32(c.scope, info, "rowsPerImage"),
    }
}

/// Bytes of an `ArrayBuffer`/view argument, with the element size of the view.
pub(crate) fn source_bytes<'s>(c: &mut Ctx<'_, 's, '_>, index: i32) -> Option<(Vec<u8>, usize)> {
    let value = c.arg(index);
    let bytes = aries_v8_util::buffer_source_bytes_from_value(c.scope, value)?;
    let element = v8::Local::<v8::TypedArray>::try_from(value)
        .ok()
        .and_then(|array| {
            let length = array.length();
            (length > 0).then(|| bytes.len() / length)
        })
        .filter(|size| *size > 0)
        .unwrap_or(1);
    Some((bytes, element))
}
