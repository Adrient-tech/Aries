//! Bind group layouts, pipeline layouts, bind groups, shader modules and
//! compute/render pipelines.

use std::{num::NonZeroU64, rc::Rc};

use crate::{
    adapter::{label_of, this_device},
    convert::{
        parse_blend_factor, parse_blend_operation, parse_compare, parse_face, parse_front_face,
        parse_index_format, parse_stencil_operation, parse_step_mode, parse_texture_format,
        parse_topology, parse_vertex_format, parse_view_dimension,
    },
    ctx::{
        Ctx, Out, array_items, entry_of, prop, prop_bool, prop_enum, prop_f64, prop_object,
        prop_string, prop_u32, set_data, set_number, set_string,
    },
    resources::{BufferEntry, SamplerEntry, TextureViewEntry},
};

pub(crate) struct BindGroupLayoutEntry {
    pub(crate) layout: wgpu::BindGroupLayout,
}

pub(crate) struct PipelineLayoutEntry {
    pub(crate) layout: wgpu::PipelineLayout,
}

pub(crate) struct BindGroupEntry {
    pub(crate) group: wgpu::BindGroup,
}

pub(crate) struct ShaderModuleEntry {
    pub(crate) module: wgpu::ShaderModule,
    pub(crate) source: String,
}

pub(crate) struct ComputePipelineEntry {
    pub(crate) pipeline: wgpu::ComputePipeline,
}

pub(crate) struct RenderPipelineEntry {
    pub(crate) pipeline: wgpu::RenderPipeline,
}

fn finish<'s>(object: Option<v8::Local<'s, v8::Object>>) -> Out<'s> {
    match object {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

// --- Bind group layouts --------------------------------------------------------

pub(crate) fn device_create_bind_group_layout<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("createBindGroupLayout() expects a descriptor.");
    };
    let label = label_of(c, Some(descriptor));
    let mut entries = Vec::new();
    if let Some(list) = prop(c.scope, descriptor, "entries")
        && let Some(items) = array_items(c.scope, list)
    {
        for item in items {
            let Ok(object) = v8::Local::<v8::Object>::try_from(item) else {
                return c.throw_type("GPUBindGroupLayoutDescriptor.entries must hold objects.");
            };
            let Some(entry) = read_layout_entry(c, object) else {
                return Out::Fail;
            };
            entries.push(entry);
        }
    }
    let layout = device.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: label.as_deref(),
        entries: &entries,
    });
    finish(c.wrap("GPUBindGroupLayout", label, BindGroupLayoutEntry { layout }))
}

fn read_layout_entry<'s>(
    c: &mut Ctx<'_, 's, '_>,
    object: v8::Local<'s, v8::Object>,
) -> Option<wgpu::BindGroupLayoutEntry> {
    let binding = prop_u32(c.scope, object, "binding")?;
    let visibility = wgpu::ShaderStages::from_bits_truncate(prop_u32(c.scope, object, "visibility").unwrap_or(0));
    let ty = if let Some(buffer) = prop_object(c.scope, object, "buffer") {
        let ty = match prop_string(c.scope, buffer, "type").as_deref() {
            Some("storage") => wgpu::BufferBindingType::Storage { read_only: false },
            Some("read-only-storage") => wgpu::BufferBindingType::Storage { read_only: true },
            _ => wgpu::BufferBindingType::Uniform,
        };
        wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: prop_bool(c.scope, buffer, "hasDynamicOffset").unwrap_or(false),
            min_binding_size: prop_f64(c.scope, buffer, "minBindingSize")
                .and_then(|size| NonZeroU64::new(size as u64)),
        }
    } else if let Some(sampler) = prop_object(c.scope, object, "sampler") {
        wgpu::BindingType::Sampler(match prop_string(c.scope, sampler, "type").as_deref() {
            Some("non-filtering") => wgpu::SamplerBindingType::NonFiltering,
            Some("comparison") => wgpu::SamplerBindingType::Comparison,
            _ => wgpu::SamplerBindingType::Filtering,
        })
    } else if let Some(texture) = prop_object(c.scope, object, "texture") {
        let sample_type = match prop_string(c.scope, texture, "sampleType").as_deref() {
            Some("unfilterable-float") => wgpu::TextureSampleType::Float { filterable: false },
            Some("depth") => wgpu::TextureSampleType::Depth,
            Some("sint") => wgpu::TextureSampleType::Sint,
            Some("uint") => wgpu::TextureSampleType::Uint,
            _ => wgpu::TextureSampleType::Float { filterable: true },
        };
        let view_dimension = prop_enum(c.scope, texture, "viewDimension", parse_view_dimension, "GPUTextureViewDimension")
            .ok()?
            .unwrap_or(wgpu::TextureViewDimension::D2);
        wgpu::BindingType::Texture {
            sample_type,
            view_dimension,
            multisampled: prop_bool(c.scope, texture, "multisampled").unwrap_or(false),
        }
    } else if let Some(storage) = prop_object(c.scope, object, "storageTexture") {
        let access = match prop_string(c.scope, storage, "access").as_deref() {
            Some("read-only") => wgpu::StorageTextureAccess::ReadOnly,
            Some("read-write") => wgpu::StorageTextureAccess::ReadWrite,
            _ => wgpu::StorageTextureAccess::WriteOnly,
        };
        let format = prop_enum(c.scope, storage, "format", parse_texture_format, "GPUTextureFormat").ok()??;
        let view_dimension = prop_enum(c.scope, storage, "viewDimension", parse_view_dimension, "GPUTextureViewDimension")
            .ok()?
            .unwrap_or(wgpu::TextureViewDimension::D2);
        wgpu::BindingType::StorageTexture { access, format, view_dimension }
    } else {
        c.throw_type("A GPUBindGroupLayoutEntry needs a buffer, sampler, texture or storageTexture.");
        return None;
    };
    Some(wgpu::BindGroupLayoutEntry { binding, visibility, ty, count: None })
}

pub(crate) fn device_create_pipeline_layout<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("createPipelineLayout() expects a descriptor.");
    };
    let label = label_of(c, Some(descriptor));
    let mut held: Vec<Option<Rc<BindGroupLayoutEntry>>> = Vec::new();
    if let Some(list) = prop(c.scope, descriptor, "bindGroupLayouts")
        && let Some(items) = array_items(c.scope, list)
    {
        for item in items {
            if item.is_null_or_undefined() {
                held.push(None);
            } else if let Some(layout) = entry_of::<BindGroupLayoutEntry>(c.scope, item) {
                held.push(Some(layout));
            } else {
                return c.throw_type("bindGroupLayouts must hold GPUBindGroupLayout objects.");
            }
        }
    }
    let layouts: Vec<Option<&wgpu::BindGroupLayout>> =
        held.iter().map(|layout| layout.as_ref().map(|layout| &layout.layout)).collect();
    let layout = device.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: label.as_deref(),
        bind_group_layouts: &layouts,
        immediate_size: 0,
    });
    finish(c.wrap("GPUPipelineLayout", label, PipelineLayoutEntry { layout }))
}

// --- Bind groups ----------------------------------------------------------------

enum Held {
    Buffer { buffer: Rc<BufferEntry>, offset: u64, size: Option<NonZeroU64> },
    Sampler(Rc<SamplerEntry>),
    View(Rc<TextureViewEntry>),
}

pub(crate) fn device_create_bind_group<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("createBindGroup() expects a descriptor.");
    };
    let label = label_of(c, Some(descriptor));
    let Some(layout_value) = prop(c.scope, descriptor, "layout") else {
        return c.throw_type("GPUBindGroupDescriptor.layout is required.");
    };
    let Some(layout) = entry_of::<BindGroupLayoutEntry>(c.scope, layout_value) else {
        return c.throw_type("GPUBindGroupDescriptor.layout is not a GPUBindGroupLayout.");
    };
    let mut held: Vec<(u32, Held)> = Vec::new();
    if let Some(list) = prop(c.scope, descriptor, "entries")
        && let Some(items) = array_items(c.scope, list)
    {
        for item in items {
            let Ok(object) = v8::Local::<v8::Object>::try_from(item) else {
                return c.throw_type("GPUBindGroupDescriptor.entries must hold objects.");
            };
            let Some(binding) = prop_u32(c.scope, object, "binding") else {
                return c.throw_type("GPUBindGroupEntry.binding is required.");
            };
            let Some(resource) = prop(c.scope, object, "resource") else {
                return c.throw_type("GPUBindGroupEntry.resource is required.");
            };
            let resource = if let Some(sampler) = entry_of::<SamplerEntry>(c.scope, resource) {
                Held::Sampler(sampler)
            } else if let Some(view) = entry_of::<TextureViewEntry>(c.scope, resource) {
                Held::View(view)
            } else if let Some(buffer) = entry_of::<BufferEntry>(c.scope, resource) {
                // A bare GPUBuffer binds the whole buffer.
                Held::Buffer { buffer, offset: 0, size: None }
            } else if let Ok(binding_object) = v8::Local::<v8::Object>::try_from(resource) {
                let Some(buffer_value) = prop(c.scope, binding_object, "buffer") else {
                    return c.throw_type("GPUBindGroupEntry.resource is not a valid binding resource.");
                };
                let Some(buffer) = entry_of::<BufferEntry>(c.scope, buffer_value) else {
                    return c.throw_type("GPUBufferBinding.buffer is not a GPUBuffer.");
                };
                let offset = prop_f64(c.scope, binding_object, "offset").unwrap_or(0.0).max(0.0) as u64;
                let size = prop_f64(c.scope, binding_object, "size").and_then(|size| NonZeroU64::new(size as u64));
                Held::Buffer { buffer, offset, size }
            } else {
                return c.throw_type("GPUBindGroupEntry.resource is not a valid binding resource.");
            };
            held.push((binding, resource));
        }
    }
    let entries: Vec<wgpu::BindGroupEntry<'_>> = held
        .iter()
        .map(|(binding, held)| wgpu::BindGroupEntry {
            binding: *binding,
            resource: match held {
                Held::Buffer { buffer, offset, size } => wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer.buffer,
                    offset: *offset,
                    size: *size,
                }),
                Held::Sampler(sampler) => wgpu::BindingResource::Sampler(&sampler.sampler),
                Held::View(view) => wgpu::BindingResource::TextureView(&view.view),
            },
        })
        .collect();
    let group = device.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: label.as_deref(),
        layout: &layout.layout,
        entries: &entries,
    });
    finish(c.wrap("GPUBindGroup", label, BindGroupEntry { group }))
}

// --- Shader modules ----------------------------------------------------------------

pub(crate) fn device_create_shader_module<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("createShaderModule() expects a descriptor.");
    };
    let Some(code) = prop_string(c.scope, descriptor, "code") else {
        return c.throw_type("GPUShaderModuleDescriptor.code is required.");
    };
    let label = label_of(c, Some(descriptor));
    let module = device.device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: label.as_deref(),
        source: wgpu::ShaderSource::Wgsl(code.clone().into()),
    });
    finish(c.wrap("GPUShaderModule", label, ShaderModuleEntry { module, source: code }))
}

/// `shaderModule.getCompilationInfo()`: report WGSL parse errors with
/// positions. The text is checked again with the same WGSL front end wgpu
/// uses; wgpu itself reports validation errors through error scopes.
pub(crate) fn shader_get_compilation_info<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(module) = c.entry::<ShaderModuleEntry>() else {
        return Out::Fail;
    };
    let info = v8::Object::new(c.scope);
    let mut messages: Vec<v8::Local<'s, v8::Value>> = Vec::new();
    if let Err(error) = naga::front::wgsl::parse_str(&module.source) {
        let message = v8::Object::new(c.scope);
        set_string(c.scope, message, "message", &error.emit_to_string(&module.source));
        set_string(c.scope, message, "type", "error");
        let location = error.location(&module.source);
        set_number(c.scope, message, "lineNum", location.as_ref().map_or(0.0, |l| f64::from(l.line_number)));
        set_number(c.scope, message, "linePos", location.as_ref().map_or(0.0, |l| f64::from(l.line_position)));
        set_number(c.scope, message, "offset", location.as_ref().map_or(0.0, |l| f64::from(l.offset)));
        set_number(c.scope, message, "length", location.as_ref().map_or(0.0, |l| f64::from(l.length)));
        messages.push(message.into());
    }
    let messages = v8::Array::new_with_elements(c.scope, &messages);
    set_data(c.scope, info, "messages", messages.into());
    c.resolved(info.into())
}

// --- Pipelines ------------------------------------------------------------------

/// `constants` of a programmable stage as owned (name, value) pairs.
fn read_constants<'s>(c: &mut Ctx<'_, 's, '_>, stage: v8::Local<'s, v8::Object>) -> Vec<(String, f64)> {
    let mut constants = Vec::new();
    if let Some(object) = prop_object(c.scope, stage, "constants")
        && let Some(names) = object.get_own_property_names(c.scope, Default::default())
    {
        for index in 0..names.length() {
            let Some(name) = names.get_index(c.scope, index) else {
                continue;
            };
            let key = name.to_string(c.scope).map(|text| text.to_rust_string_lossy(c.scope)).unwrap_or_default();
            let value = object
                .get(c.scope, name)
                .and_then(|value| value.number_value(c.scope))
                .unwrap_or(0.0);
            constants.push((key, value));
        }
    }
    constants
}

struct Stage {
    module: Rc<ShaderModuleEntry>,
    entry_point: Option<String>,
    constants: Vec<(String, f64)>,
}

fn read_stage<'s>(c: &mut Ctx<'_, 's, '_>, stage: v8::Local<'s, v8::Object>) -> Option<Stage> {
    let Some(module_value) = prop(c.scope, stage, "module") else {
        c.throw_type("A programmable stage needs a module.");
        return None;
    };
    let Some(module) = entry_of::<ShaderModuleEntry>(c.scope, module_value) else {
        c.throw_type("The stage module is not a GPUShaderModule.");
        return None;
    };
    Some(Stage {
        module,
        entry_point: prop_string(c.scope, stage, "entryPoint"),
        constants: read_constants(c, stage),
    })
}

/// `layout`: a `GPUPipelineLayout` or `"auto"`.
fn read_layout<'s>(
    c: &mut Ctx<'_, 's, '_>,
    descriptor: v8::Local<'s, v8::Object>,
) -> Result<Option<Rc<PipelineLayoutEntry>>, ()> {
    let Some(value) = prop(c.scope, descriptor, "layout") else {
        c.throw_type("GPUPipelineDescriptor.layout is required.");
        return Err(());
    };
    if value.is_string() {
        return Ok(None);
    }
    match entry_of::<PipelineLayoutEntry>(c.scope, value) {
        Some(layout) => Ok(Some(layout)),
        None => {
            c.throw_type("GPUPipelineDescriptor.layout is not a GPUPipelineLayout.");
            Err(())
        }
    }
}

pub(crate) fn device_create_compute_pipeline<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("createComputePipeline() expects a descriptor.");
    };
    let label = label_of(c, Some(descriptor));
    let Ok(layout) = read_layout(c, descriptor) else {
        return Out::Fail;
    };
    let Some(stage_object) = prop_object(c.scope, descriptor, "compute") else {
        return c.throw_type("GPUComputePipelineDescriptor.compute is required.");
    };
    let Some(stage) = read_stage(c, stage_object) else {
        return Out::Fail;
    };
    let constants: Vec<(&str, f64)> = stage.constants.iter().map(|(name, value)| (name.as_str(), *value)).collect();
    let pipeline = device.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: label.as_deref(),
        layout: layout.as_ref().map(|layout| &layout.layout),
        module: &stage.module.module,
        entry_point: stage.entry_point.as_deref(),
        compilation_options: wgpu::PipelineCompilationOptions {
            constants: &constants,
            zero_initialize_workgroup_memory: true,
        },
        cache: None,
    });
    finish(c.wrap("GPUComputePipeline", label, ComputePipelineEntry { pipeline }))
}

pub(crate) fn device_create_compute_pipeline_async<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    match device_create_compute_pipeline(c) {
        Out::Value(pipeline) => c.resolved(pipeline),
        other => other,
    }
}

pub(crate) fn compute_pipeline_get_bind_group_layout<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(pipeline) = c.entry::<ComputePipelineEntry>() else {
        return Out::Fail;
    };
    let index = c.uint(0);
    let layout = pipeline.pipeline.get_bind_group_layout(index);
    finish(c.wrap("GPUBindGroupLayout", None, BindGroupLayoutEntry { layout }))
}

pub(crate) fn render_pipeline_get_bind_group_layout<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(pipeline) = c.entry::<RenderPipelineEntry>() else {
        return Out::Fail;
    };
    let index = c.uint(0);
    let layout = pipeline.pipeline.get_bind_group_layout(index);
    finish(c.wrap("GPUBindGroupLayout", None, BindGroupLayoutEntry { layout }))
}

fn stencil_face<'s>(
    c: &mut Ctx<'_, 's, '_>,
    object: Option<v8::Local<'s, v8::Object>>,
) -> Option<wgpu::StencilFaceState> {
    let mut face = wgpu::StencilFaceState::IGNORE;
    if let Some(object) = object {
        if let Some(compare) = prop_enum(c.scope, object, "compare", parse_compare, "GPUCompareFunction").ok()? {
            face.compare = compare;
        }
        for (name, slot) in [("failOp", 0), ("depthFailOp", 1), ("passOp", 2)] {
            if let Some(operation) =
                prop_enum(c.scope, object, name, parse_stencil_operation, "GPUStencilOperation").ok()?
            {
                match slot {
                    0 => face.fail_op = operation,
                    1 => face.depth_fail_op = operation,
                    _ => face.pass_op = operation,
                }
            }
        }
    }
    Some(face)
}

fn blend_component<'s>(
    c: &mut Ctx<'_, 's, '_>,
    object: Option<v8::Local<'s, v8::Object>>,
) -> Option<wgpu::BlendComponent> {
    let mut component = wgpu::BlendComponent::REPLACE;
    if let Some(object) = object {
        if let Some(operation) = prop_enum(c.scope, object, "operation", parse_blend_operation, "GPUBlendOperation").ok()? {
            component.operation = operation;
        }
        if let Some(factor) = prop_enum(c.scope, object, "srcFactor", parse_blend_factor, "GPUBlendFactor").ok()? {
            component.src_factor = factor;
        }
        if let Some(factor) = prop_enum(c.scope, object, "dstFactor", parse_blend_factor, "GPUBlendFactor").ok()? {
            component.dst_factor = factor;
        }
    }
    Some(component)
}

pub(crate) fn device_create_render_pipeline<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("createRenderPipeline() expects a descriptor.");
    };
    let label = label_of(c, Some(descriptor));
    let Ok(layout) = read_layout(c, descriptor) else {
        return Out::Fail;
    };

    // Vertex stage and its buffer layouts.
    let Some(vertex_object) = prop_object(c.scope, descriptor, "vertex") else {
        return c.throw_type("GPURenderPipelineDescriptor.vertex is required.");
    };
    let Some(vertex) = read_stage(c, vertex_object) else {
        return Out::Fail;
    };
    let mut attribute_lists: Vec<Vec<wgpu::VertexAttribute>> = Vec::new();
    let mut buffer_meta: Vec<(u64, wgpu::VertexStepMode)> = Vec::new();
    if let Some(list) = prop(c.scope, vertex_object, "buffers")
        && let Some(items) = array_items(c.scope, list)
    {
        for item in items {
            // A null entry is an unused vertex buffer slot.
            let Ok(buffer) = v8::Local::<v8::Object>::try_from(item) else {
                attribute_lists.push(Vec::new());
                buffer_meta.push((0, wgpu::VertexStepMode::Vertex));
                continue;
            };
            let stride = prop_f64(c.scope, buffer, "arrayStride").unwrap_or(0.0) as u64;
            let Ok(step) = prop_enum(c.scope, buffer, "stepMode", parse_step_mode, "GPUVertexStepMode") else {
                return Out::Fail;
            };
            let mut attributes = Vec::new();
            if let Some(list) = prop(c.scope, buffer, "attributes")
                && let Some(items) = array_items(c.scope, list)
            {
                for item in items {
                    let Ok(attribute) = v8::Local::<v8::Object>::try_from(item) else {
                        return c.throw_type("GPUVertexBufferLayout.attributes must hold objects.");
                    };
                    let Ok(Some(format)) =
                        prop_enum(c.scope, attribute, "format", parse_vertex_format, "GPUVertexFormat")
                    else {
                        return c.throw_type("GPUVertexAttribute.format is required.");
                    };
                    attributes.push(wgpu::VertexAttribute {
                        format,
                        offset: prop_f64(c.scope, attribute, "offset").unwrap_or(0.0) as u64,
                        shader_location: prop_u32(c.scope, attribute, "shaderLocation").unwrap_or(0),
                    });
                }
            }
            attribute_lists.push(attributes);
            buffer_meta.push((stride, step.unwrap_or(wgpu::VertexStepMode::Vertex)));
        }
    }
    let vertex_buffers: Vec<wgpu::VertexBufferLayout<'_>> = attribute_lists
        .iter()
        .zip(&buffer_meta)
        .map(|(attributes, (stride, step))| wgpu::VertexBufferLayout {
            array_stride: *stride,
            step_mode: *step,
            attributes,
        })
        .collect();

    // Primitive state.
    let mut primitive = wgpu::PrimitiveState::default();
    if let Some(object) = prop_object(c.scope, descriptor, "primitive") {
        if let Ok(Some(topology)) = prop_enum(c.scope, object, "topology", parse_topology, "GPUPrimitiveTopology") {
            primitive.topology = topology;
        }
        if let Ok(Some(format)) = prop_enum(c.scope, object, "stripIndexFormat", parse_index_format, "GPUIndexFormat") {
            primitive.strip_index_format = Some(format);
        }
        if let Ok(Some(face)) = prop_enum(c.scope, object, "frontFace", parse_front_face, "GPUFrontFace") {
            primitive.front_face = face;
        }
        // "none" (the default) disables culling.
        primitive.cull_mode = prop_string(c.scope, object, "cullMode").as_deref().and_then(parse_face);
        primitive.unclipped_depth = prop_bool(c.scope, object, "unclippedDepth").unwrap_or(false);
    }

    // Depth/stencil state.
    let mut depth_stencil = None;
    if let Some(object) = prop_object(c.scope, descriptor, "depthStencil") {
        let Ok(Some(format)) = prop_enum(c.scope, object, "format", parse_texture_format, "GPUTextureFormat") else {
            return c.throw_type("GPUDepthStencilState.format is required.");
        };
        let compare = prop_enum(c.scope, object, "depthCompare", parse_compare, "GPUCompareFunction")
            .ok()
            .flatten();
        let front_object = prop_object(c.scope, object, "stencilFront");
        let Some(front) = stencil_face(c, front_object) else {
            return Out::Fail;
        };
        let back_object = prop_object(c.scope, object, "stencilBack");
        let Some(back) = stencil_face(c, back_object) else {
            return Out::Fail;
        };
        depth_stencil = Some(wgpu::DepthStencilState {
            format,
            depth_write_enabled: prop_bool(c.scope, object, "depthWriteEnabled"),
            depth_compare: compare,
            stencil: wgpu::StencilState {
                front,
                back,
                read_mask: prop_u32(c.scope, object, "stencilReadMask").unwrap_or(0xFFFF_FFFF),
                write_mask: prop_u32(c.scope, object, "stencilWriteMask").unwrap_or(0xFFFF_FFFF),
            },
            bias: wgpu::DepthBiasState {
                constant: prop_f64(c.scope, object, "depthBias").unwrap_or(0.0) as i32,
                slope_scale: prop_f64(c.scope, object, "depthBiasSlopeScale").unwrap_or(0.0) as f32,
                clamp: prop_f64(c.scope, object, "depthBiasClamp").unwrap_or(0.0) as f32,
            },
        });
    }

    // Multisampling.
    let mut multisample = wgpu::MultisampleState::default();
    if let Some(object) = prop_object(c.scope, descriptor, "multisample") {
        multisample.count = prop_u32(c.scope, object, "count").unwrap_or(1);
        multisample.mask = prop_f64(c.scope, object, "mask").map_or(!0, |mask| mask as u64);
        multisample.alpha_to_coverage_enabled = prop_bool(c.scope, object, "alphaToCoverageEnabled").unwrap_or(false);
    }

    // Fragment stage and its color targets.
    let mut fragment_stage = None;
    let mut targets: Vec<Option<wgpu::ColorTargetState>> = Vec::new();
    if let Some(fragment_object) = prop_object(c.scope, descriptor, "fragment") {
        let Some(stage) = read_stage(c, fragment_object) else {
            return Out::Fail;
        };
        if let Some(list) = prop(c.scope, fragment_object, "targets")
            && let Some(items) = array_items(c.scope, list)
        {
            for item in items {
                let Ok(target) = v8::Local::<v8::Object>::try_from(item) else {
                    targets.push(None);
                    continue;
                };
                let Ok(Some(format)) = prop_enum(c.scope, target, "format", parse_texture_format, "GPUTextureFormat")
                else {
                    return c.throw_type("GPUColorTargetState.format is required.");
                };
                let blend = if let Some(blend) = prop_object(c.scope, target, "blend") {
                    let color_object = prop_object(c.scope, blend, "color");
                    let alpha_object = prop_object(c.scope, blend, "alpha");
                    let (Some(color), Some(alpha)) = (blend_component(c, color_object), blend_component(c, alpha_object))
                    else {
                        return Out::Fail;
                    };
                    Some(wgpu::BlendState { color, alpha })
                } else {
                    None
                };
                targets.push(Some(wgpu::ColorTargetState {
                    format,
                    blend,
                    write_mask: wgpu::ColorWrites::from_bits_truncate(
                        prop_u32(c.scope, target, "writeMask").unwrap_or(0xF),
                    ),
                }));
            }
        }
        fragment_stage = Some(stage);
    }

    let vertex_constants: Vec<(&str, f64)> = vertex.constants.iter().map(|(n, v)| (n.as_str(), *v)).collect();
    let fragment_constants: Vec<(&str, f64)> = fragment_stage
        .as_ref()
        .map(|stage| stage.constants.iter().map(|(n, v)| (n.as_str(), *v)).collect())
        .unwrap_or_default();
    let pipeline = device.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: label.as_deref(),
        layout: layout.as_ref().map(|layout| &layout.layout),
        vertex: wgpu::VertexState {
            module: &vertex.module.module,
            entry_point: vertex.entry_point.as_deref(),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &vertex_constants,
                zero_initialize_workgroup_memory: true,
            },
            buffers: &vertex_buffers,
        },
        primitive,
        depth_stencil,
        multisample,
        fragment: fragment_stage.as_ref().map(|stage| wgpu::FragmentState {
            module: &stage.module.module,
            entry_point: stage.entry_point.as_deref(),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &fragment_constants,
                zero_initialize_workgroup_memory: true,
            },
            targets: &targets,
        }),
        multiview_mask: None,
        cache: None,
    });
    finish(c.wrap("GPURenderPipeline", label, RenderPipelineEntry { pipeline }))
}

pub(crate) fn device_create_render_pipeline_async<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    match device_create_render_pipeline(c) {
        Out::Value(pipeline) => c.resolved(pipeline),
        other => other,
    }
}
