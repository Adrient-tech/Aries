//! Command encoders, compute/render passes and command buffers.

use std::{cell::RefCell, rc::Rc};

use crate::{
    adapter::{DeviceEntry, label_of, this_device},
    convert::parse_index_format,
    ctx::{Ctx, Out, array_items, entry_of, prop, prop_bool, prop_f64, prop_object, prop_string, prop_u32},
    pipelines::{BindGroupEntry, ComputePipelineEntry, RenderPipelineEntry},
    resources::{BufferEntry, TextureViewEntry, buffer_layout, extent, texture_copy},
};

pub(crate) struct CommandEncoderEntry {
    encoder: RefCell<Option<wgpu::CommandEncoder>>,
    #[allow(dead_code)]
    device: Rc<DeviceEntry>,
}

pub(crate) struct CommandBufferEntry {
    pub(crate) buffer: RefCell<Option<wgpu::CommandBuffer>>,
}

pub(crate) struct ComputePassEntry {
    pass: RefCell<Option<wgpu::ComputePass<'static>>>,
}

pub(crate) struct RenderPassEntry {
    pass: RefCell<Option<wgpu::RenderPass<'static>>>,
}

pub(crate) fn device_create_command_encoder<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(descriptor) = c.dictionary(0) else {
        return Out::Fail;
    };
    let label = label_of(c, descriptor);
    let encoder = device
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: label.as_deref() });
    match c.wrap(
        "GPUCommandEncoder",
        label,
        CommandEncoderEntry { encoder: RefCell::new(Some(encoder)), device },
    ) {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

/// Run `f` on the encoder behind `this`; a finished encoder is an error.
fn with_encoder<'s, R>(
    c: &mut Ctx<'_, 's, '_>,
    f: impl FnOnce(&mut Ctx<'_, 's, '_>, &mut wgpu::CommandEncoder) -> Option<R>,
) -> Option<R> {
    let entry = c.entry::<CommandEncoderEntry>()?;
    let mut slot = entry.encoder.borrow_mut();
    let Some(encoder) = slot.as_mut() else {
        aries_v8_util::throw_dom_exception(c.scope, "InvalidStateError", "The command encoder was already finished.");
        return None;
    };
    f(c, encoder)
}

pub(crate) fn encoder_begin_compute_pass<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Ok(descriptor) = c.dictionary(0) else {
        return Out::Fail;
    };
    let label = label_of(c, descriptor);
    let pass = with_encoder(c, |_, encoder| {
        Some(
            encoder
                .begin_compute_pass(&wgpu::ComputePassDescriptor { label: label.as_deref(), timestamp_writes: None })
                .forget_lifetime(),
        )
    });
    let Some(pass) = pass else {
        return Out::Fail;
    };
    match c.wrap("GPUComputePassEncoder", label, ComputePassEntry { pass: RefCell::new(Some(pass)) }) {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

/// `GPUColor`: `[r, g, b, a]` or `{r, g, b, a}`; defaults to transparent black.
fn read_color<'s>(c: &mut Ctx<'_, 's, '_>, value: Option<v8::Local<'s, v8::Value>>) -> wgpu::Color {
    let mut color = [0.0f64; 4];
    if let Some(value) = value {
        if let Some(items) = array_items(c.scope, value) {
            for (slot, item) in color.iter_mut().zip(items) {
                *slot = item.number_value(c.scope).unwrap_or(0.0);
            }
        } else if let Ok(object) = v8::Local::<v8::Object>::try_from(value) {
            for (slot, name) in color.iter_mut().zip(["r", "g", "b", "a"]) {
                *slot = prop_f64(c.scope, object, name).unwrap_or(0.0);
            }
        }
    }
    wgpu::Color { r: color[0], g: color[1], b: color[2], a: color[3] }
}

fn store_op(text: Option<String>) -> wgpu::StoreOp {
    if text.as_deref() == Some("discard") { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store }
}

struct ColorHeld {
    view: Rc<TextureViewEntry>,
    resolve: Option<Rc<TextureViewEntry>>,
    depth_slice: Option<u32>,
    ops: wgpu::Operations<wgpu::Color>,
}

pub(crate) fn encoder_begin_render_pass<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("beginRenderPass() expects a GPURenderPassDescriptor.");
    };
    let label = label_of(c, Some(descriptor));
    let mut colors: Vec<Option<ColorHeld>> = Vec::new();
    if let Some(list) = prop(c.scope, descriptor, "colorAttachments")
        && let Some(items) = array_items(c.scope, list)
    {
        for item in items {
            let Ok(attachment) = v8::Local::<v8::Object>::try_from(item) else {
                colors.push(None);
                continue;
            };
            let Some(view_value) = prop(c.scope, attachment, "view") else {
                return c.throw_type("GPURenderPassColorAttachment.view is required.");
            };
            let Some(view) = entry_of::<TextureViewEntry>(c.scope, view_value) else {
                return c.throw_type("GPURenderPassColorAttachment.view is not a GPUTextureView.");
            };
            let resolve = prop(c.scope, attachment, "resolveTarget")
                .and_then(|value| entry_of::<TextureViewEntry>(c.scope, value));
            let clear_value = prop(c.scope, attachment, "clearValue");
            let clear = read_color(c, clear_value);
            let load = match prop_string(c.scope, attachment, "loadOp").as_deref() {
                Some("load") => wgpu::LoadOp::Load,
                _ => wgpu::LoadOp::Clear(clear),
            };
            let store = store_op(prop_string(c.scope, attachment, "storeOp"));
            colors.push(Some(ColorHeld {
                view,
                resolve,
                depth_slice: prop_u32(c.scope, attachment, "depthSlice"),
                ops: wgpu::Operations { load, store },
            }));
        }
    }
    let color_attachments: Vec<Option<wgpu::RenderPassColorAttachment<'_>>> = colors
        .iter()
        .map(|held| {
            held.as_ref().map(|held| wgpu::RenderPassColorAttachment {
                view: &held.view.view,
                depth_slice: held.depth_slice,
                resolve_target: held.resolve.as_ref().map(|resolve| &resolve.view),
                ops: held.ops.clone(),
            })
        })
        .collect();

    let mut depth_view = None;
    let mut depth_ops = None;
    let mut stencil_ops = None;
    if let Some(depth) = prop_object(c.scope, descriptor, "depthStencilAttachment") {
        let Some(view_value) = prop(c.scope, depth, "view") else {
            return c.throw_type("GPURenderPassDepthStencilAttachment.view is required.");
        };
        let Some(view) = entry_of::<TextureViewEntry>(c.scope, view_value) else {
            return c.throw_type("GPURenderPassDepthStencilAttachment.view is not a GPUTextureView.");
        };
        if !prop_bool(c.scope, depth, "depthReadOnly").unwrap_or(false) {
            let clear = prop_f64(c.scope, depth, "depthClearValue").unwrap_or(1.0) as f32;
            let load = match prop_string(c.scope, depth, "depthLoadOp").as_deref() {
                Some("load") => wgpu::LoadOp::Load,
                _ => wgpu::LoadOp::Clear(clear),
            };
            depth_ops = Some(wgpu::Operations { load, store: store_op(prop_string(c.scope, depth, "depthStoreOp")) });
        }
        if !prop_bool(c.scope, depth, "stencilReadOnly").unwrap_or(false)
            && prop_string(c.scope, depth, "stencilLoadOp").is_some()
        {
            let clear = prop_u32(c.scope, depth, "stencilClearValue").unwrap_or(0);
            let load = match prop_string(c.scope, depth, "stencilLoadOp").as_deref() {
                Some("load") => wgpu::LoadOp::Load,
                _ => wgpu::LoadOp::Clear(clear),
            };
            stencil_ops =
                Some(wgpu::Operations { load, store: store_op(prop_string(c.scope, depth, "stencilStoreOp")) });
        }
        depth_view = Some(view);
    }
    let depth_stencil_attachment = depth_view.as_ref().map(|view| wgpu::RenderPassDepthStencilAttachment {
        view: &view.view,
        depth_ops,
        stencil_ops,
    });

    let pass = with_encoder(c, |_, encoder| {
        Some(
            encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: label.as_deref(),
                    color_attachments: &color_attachments,
                    depth_stencil_attachment,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime(),
        )
    });
    let Some(pass) = pass else {
        return Out::Fail;
    };
    match c.wrap("GPURenderPassEncoder", label, RenderPassEntry { pass: RefCell::new(Some(pass)) }) {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

pub(crate) fn encoder_copy_buffer_to_buffer<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(source) = c.arg_entry::<BufferEntry>(0, "GPUBuffer") else {
        return Out::Fail;
    };
    // copyBufferToBuffer(src, srcOffset, dst, dstOffset, size) or the short
    // form copyBufferToBuffer(src, dst, size?).
    let (source_offset, destination, destination_offset, size) = if c.arg(1).is_number() {
        let Some(destination) = c.arg_entry::<BufferEntry>(2, "GPUBuffer") else {
            return Out::Fail;
        };
        let size = (!c.arg(4).is_undefined()).then(|| c.number(4).max(0.0) as u64);
        (c.number(1).max(0.0) as u64, destination, c.number(3).max(0.0) as u64, size)
    } else {
        let Some(destination) = c.arg_entry::<BufferEntry>(1, "GPUBuffer") else {
            return Out::Fail;
        };
        let size = (!c.arg(2).is_undefined()).then(|| c.number(2).max(0.0) as u64);
        (0, destination, 0, size)
    };
    let done = with_encoder(c, |_, encoder| {
        encoder.copy_buffer_to_buffer(&source.buffer, source_offset, &destination.buffer, destination_offset, size);
        Some(())
    });
    if done.is_some() { Out::Undefined } else { Out::Fail }
}

pub(crate) fn encoder_copy_buffer_to_texture<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Ok(Some(source)) = c.dictionary(0) else {
        return c.throw_type("copyBufferToTexture() expects a GPUTexelCopyBufferInfo.");
    };
    let Ok(Some(destination)) = c.dictionary(1) else {
        return c.throw_type("copyBufferToTexture() expects a GPUTexelCopyTextureInfo.");
    };
    let Some(buffer_value) = prop(c.scope, source, "buffer") else {
        return c.throw_type("GPUTexelCopyBufferInfo.buffer is required.");
    };
    let Some(buffer) = entry_of::<BufferEntry>(c.scope, buffer_value) else {
        return c.throw_type("GPUTexelCopyBufferInfo.buffer is not a GPUBuffer.");
    };
    let layout = buffer_layout(c, source);
    let Some(copy) = texture_copy(c, destination) else {
        return Out::Fail;
    };
    let size_value = c.arg(2);
    let Some(size) = extent(c, size_value) else {
        return Out::Fail;
    };
    let done = with_encoder(c, |_, encoder| {
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo { buffer: &buffer.buffer, layout },
            copy.as_wgpu(),
            size,
        );
        Some(())
    });
    if done.is_some() { Out::Undefined } else { Out::Fail }
}

pub(crate) fn encoder_copy_texture_to_buffer<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Ok(Some(source)) = c.dictionary(0) else {
        return c.throw_type("copyTextureToBuffer() expects a GPUTexelCopyTextureInfo.");
    };
    let Ok(Some(destination)) = c.dictionary(1) else {
        return c.throw_type("copyTextureToBuffer() expects a GPUTexelCopyBufferInfo.");
    };
    let Some(copy) = texture_copy(c, source) else {
        return Out::Fail;
    };
    let Some(buffer_value) = prop(c.scope, destination, "buffer") else {
        return c.throw_type("GPUTexelCopyBufferInfo.buffer is required.");
    };
    let Some(buffer) = entry_of::<BufferEntry>(c.scope, buffer_value) else {
        return c.throw_type("GPUTexelCopyBufferInfo.buffer is not a GPUBuffer.");
    };
    let layout = buffer_layout(c, destination);
    let size_value = c.arg(2);
    let Some(size) = extent(c, size_value) else {
        return Out::Fail;
    };
    let done = with_encoder(c, |_, encoder| {
        encoder.copy_texture_to_buffer(
            copy.as_wgpu(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer.buffer, layout },
            size,
        );
        Some(())
    });
    if done.is_some() { Out::Undefined } else { Out::Fail }
}

pub(crate) fn encoder_copy_texture_to_texture<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Ok(Some(source)) = c.dictionary(0) else {
        return c.throw_type("copyTextureToTexture() expects a GPUTexelCopyTextureInfo.");
    };
    let Ok(Some(destination)) = c.dictionary(1) else {
        return c.throw_type("copyTextureToTexture() expects a GPUTexelCopyTextureInfo.");
    };
    let Some(from) = texture_copy(c, source) else {
        return Out::Fail;
    };
    let Some(to) = texture_copy(c, destination) else {
        return Out::Fail;
    };
    let size_value = c.arg(2);
    let Some(size) = extent(c, size_value) else {
        return Out::Fail;
    };
    let done = with_encoder(c, |_, encoder| {
        encoder.copy_texture_to_texture(from.as_wgpu(), to.as_wgpu(), size);
        Some(())
    });
    if done.is_some() { Out::Undefined } else { Out::Fail }
}

pub(crate) fn encoder_clear_buffer<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.arg_entry::<BufferEntry>(0, "GPUBuffer") else {
        return Out::Fail;
    };
    let offset = if c.arg(1).is_undefined() { 0 } else { c.number(1).max(0.0) as u64 };
    let size = (!c.arg(2).is_undefined()).then(|| c.number(2).max(0.0) as u64);
    let done = with_encoder(c, |_, encoder| {
        encoder.clear_buffer(&buffer.buffer, offset, size);
        Some(())
    });
    if done.is_some() { Out::Undefined } else { Out::Fail }
}

pub(crate) fn encoder_finish<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(entry) = c.entry::<CommandEncoderEntry>() else {
        return Out::Fail;
    };
    let Ok(descriptor) = c.dictionary(0) else {
        return Out::Fail;
    };
    let label = label_of(c, descriptor);
    let Some(encoder) = entry.encoder.borrow_mut().take() else {
        aries_v8_util::throw_dom_exception(c.scope, "InvalidStateError", "The command encoder was already finished.");
        return Out::Fail;
    };
    let buffer = encoder.finish();
    match c.wrap("GPUCommandBuffer", label, CommandBufferEntry { buffer: RefCell::new(Some(buffer)) }) {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

/// Debug groups and markers are accepted and ignored.
pub(crate) fn noop<'s>(_c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    Out::Undefined
}

// --- Pass helpers -------------------------------------------------------------

/// Dynamic offsets for `setBindGroup`: a sequence, or `(Uint32Array, start, length)`.
fn dynamic_offsets<'s>(c: &mut Ctx<'_, 's, '_>) -> Vec<u32> {
    let value = c.arg(2);
    let mut offsets: Vec<u32> = Vec::new();
    if let Some(items) = array_items(c.scope, value) {
        offsets = items.into_iter().map(|item| item.uint32_value(c.scope).unwrap_or(0)).collect();
    } else if let Some((bytes, _)) = crate::resources::source_bytes(c, 2) {
        offsets = bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();
        if c.argc() >= 5 {
            let start = c.number(3).max(0.0) as usize;
            let length = c.number(4).max(0.0) as usize;
            offsets = offsets.into_iter().skip(start).take(length).collect();
        }
    }
    offsets
}

fn buffer_slice<'a>(buffer: &'a BufferEntry, offset: u64, size: Option<u64>) -> Option<wgpu::BufferSlice<'a>> {
    if offset >= buffer.size {
        return None;
    }
    match size {
        Some(size) => {
            let end = offset.checked_add(size).filter(|end| *end <= buffer.size && size > 0)?;
            Some(buffer.buffer.slice(offset..end))
        }
        None => Some(buffer.buffer.slice(offset..)),
    }
}

// --- Compute pass ------------------------------------------------------------------

fn with_compute<'s, R>(
    c: &mut Ctx<'_, 's, '_>,
    f: impl FnOnce(&mut Ctx<'_, 's, '_>, &mut wgpu::ComputePass<'static>) -> Option<R>,
) -> Out<'s> {
    let Some(entry) = c.entry::<ComputePassEntry>() else {
        return Out::Fail;
    };
    let mut slot = entry.pass.borrow_mut();
    let Some(pass) = slot.as_mut() else {
        aries_v8_util::throw_dom_exception(c.scope, "InvalidStateError", "The pass has already ended.");
        return Out::Fail;
    };
    match f(c, pass) {
        Some(_) => Out::Undefined,
        None => Out::Fail,
    }
}

pub(crate) fn compute_set_pipeline<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(pipeline) = c.arg_entry::<ComputePipelineEntry>(0, "GPUComputePipeline") else {
        return Out::Fail;
    };
    with_compute(c, |_, pass| {
        pass.set_pipeline(&pipeline.pipeline);
        Some(())
    })
}

pub(crate) fn compute_set_bind_group<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let index = c.uint(0);
    let group = if c.arg(1).is_null_or_undefined() {
        None
    } else {
        match c.arg_entry::<BindGroupEntry>(1, "GPUBindGroup") {
            Some(group) => Some(group),
            None => return Out::Fail,
        }
    };
    let offsets = dynamic_offsets(c);
    with_compute(c, |_, pass| {
        pass.set_bind_group(index, group.as_ref().map(|group| &group.group), &offsets);
        Some(())
    })
}

pub(crate) fn compute_dispatch<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let x = c.uint(0);
    let y = if c.arg(1).is_undefined() { 1 } else { c.uint(1) };
    let z = if c.arg(2).is_undefined() { 1 } else { c.uint(2) };
    with_compute(c, |_, pass| {
        pass.dispatch_workgroups(x, y, z);
        Some(())
    })
}

pub(crate) fn compute_dispatch_indirect<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.arg_entry::<BufferEntry>(0, "GPUBuffer") else {
        return Out::Fail;
    };
    let offset = c.number(1).max(0.0) as u64;
    with_compute(c, |_, pass| {
        pass.dispatch_workgroups_indirect(&buffer.buffer, offset);
        Some(())
    })
}

pub(crate) fn compute_end<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(entry) = c.entry::<ComputePassEntry>() else {
        return Out::Fail;
    };
    // Dropping the pass records its end into the encoder.
    drop(entry.pass.borrow_mut().take());
    Out::Undefined
}

// --- Render pass -----------------------------------------------------------------

fn with_render<'s, R>(
    c: &mut Ctx<'_, 's, '_>,
    f: impl FnOnce(&mut Ctx<'_, 's, '_>, &mut wgpu::RenderPass<'static>) -> Option<R>,
) -> Out<'s> {
    let Some(entry) = c.entry::<RenderPassEntry>() else {
        return Out::Fail;
    };
    let mut slot = entry.pass.borrow_mut();
    let Some(pass) = slot.as_mut() else {
        aries_v8_util::throw_dom_exception(c.scope, "InvalidStateError", "The pass has already ended.");
        return Out::Fail;
    };
    match f(c, pass) {
        Some(_) => Out::Undefined,
        None => Out::Fail,
    }
}

pub(crate) fn render_set_pipeline<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(pipeline) = c.arg_entry::<RenderPipelineEntry>(0, "GPURenderPipeline") else {
        return Out::Fail;
    };
    with_render(c, |_, pass| {
        pass.set_pipeline(&pipeline.pipeline);
        Some(())
    })
}

pub(crate) fn render_set_bind_group<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let index = c.uint(0);
    let group = if c.arg(1).is_null_or_undefined() {
        None
    } else {
        match c.arg_entry::<BindGroupEntry>(1, "GPUBindGroup") {
            Some(group) => Some(group),
            None => return Out::Fail,
        }
    };
    let offsets = dynamic_offsets(c);
    with_render(c, |_, pass| {
        pass.set_bind_group(index, group.as_ref().map(|group| &group.group), &offsets);
        Some(())
    })
}

pub(crate) fn render_set_vertex_buffer<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let slot = c.uint(0);
    if c.arg(1).is_null_or_undefined() {
        return Out::Undefined;
    }
    let Some(buffer) = c.arg_entry::<BufferEntry>(1, "GPUBuffer") else {
        return Out::Fail;
    };
    let offset = if c.arg(2).is_undefined() { 0 } else { c.number(2).max(0.0) as u64 };
    let size = (!c.arg(3).is_undefined()).then(|| c.number(3).max(0.0) as u64);
    with_render(c, |_, pass| {
        if let Some(slice) = buffer_slice(&buffer, offset, size) {
            pass.set_vertex_buffer(slot, slice);
        }
        Some(())
    })
}

pub(crate) fn render_set_index_buffer<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.arg_entry::<BufferEntry>(0, "GPUBuffer") else {
        return Out::Fail;
    };
    let Some(format) = parse_index_format(&c.string(1)) else {
        return c.throw_type("setIndexBuffer() expects 'uint16' or 'uint32'.");
    };
    let offset = if c.arg(2).is_undefined() { 0 } else { c.number(2).max(0.0) as u64 };
    let size = (!c.arg(3).is_undefined()).then(|| c.number(3).max(0.0) as u64);
    with_render(c, |_, pass| {
        if let Some(slice) = buffer_slice(&buffer, offset, size) {
            pass.set_index_buffer(slice, format);
        }
        Some(())
    })
}

pub(crate) fn render_draw<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let vertex_count = c.uint(0);
    let instance_count = if c.arg(1).is_undefined() { 1 } else { c.uint(1) };
    let first_vertex = c.uint(2);
    let first_instance = c.uint(3);
    with_render(c, |_, pass| {
        pass.draw(
            first_vertex..first_vertex.saturating_add(vertex_count),
            first_instance..first_instance.saturating_add(instance_count),
        );
        Some(())
    })
}

pub(crate) fn render_draw_indexed<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let index_count = c.uint(0);
    let instance_count = if c.arg(1).is_undefined() { 1 } else { c.uint(1) };
    let first_index = c.uint(2);
    let base_vertex = c.number(3) as i32;
    let first_instance = c.uint(4);
    with_render(c, |_, pass| {
        pass.draw_indexed(
            first_index..first_index.saturating_add(index_count),
            base_vertex,
            first_instance..first_instance.saturating_add(instance_count),
        );
        Some(())
    })
}

pub(crate) fn render_draw_indirect<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.arg_entry::<BufferEntry>(0, "GPUBuffer") else {
        return Out::Fail;
    };
    let offset = c.number(1).max(0.0) as u64;
    with_render(c, |_, pass| {
        pass.draw_indirect(&buffer.buffer, offset);
        Some(())
    })
}

pub(crate) fn render_draw_indexed_indirect<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(buffer) = c.arg_entry::<BufferEntry>(0, "GPUBuffer") else {
        return Out::Fail;
    };
    let offset = c.number(1).max(0.0) as u64;
    with_render(c, |_, pass| {
        pass.draw_indexed_indirect(&buffer.buffer, offset);
        Some(())
    })
}

pub(crate) fn render_set_viewport<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let values = [c.number(0), c.number(1), c.number(2), c.number(3), c.number(4), c.number(5)].map(|v| v as f32);
    with_render(c, |_, pass| {
        pass.set_viewport(values[0], values[1], values[2], values[3], values[4], values[5]);
        Some(())
    })
}

pub(crate) fn render_set_scissor_rect<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let (x, y, width, height) = (c.uint(0), c.uint(1), c.uint(2), c.uint(3));
    with_render(c, |_, pass| {
        pass.set_scissor_rect(x, y, width, height);
        Some(())
    })
}

pub(crate) fn render_set_blend_constant<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let value = c.arg(0);
    let color = read_color(c, Some(value));
    with_render(c, |_, pass| {
        pass.set_blend_constant(color);
        Some(())
    })
}

pub(crate) fn render_set_stencil_reference<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let reference = c.uint(0);
    with_render(c, |_, pass| {
        pass.set_stencil_reference(reference);
        Some(())
    })
}

pub(crate) fn render_end<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(entry) = c.entry::<RenderPassEntry>() else {
        return Out::Fail;
    };
    drop(entry.pass.borrow_mut().take());
    Out::Undefined
}
