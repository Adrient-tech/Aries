//! `navigator.gpu`, `GPUAdapter`, `GPUDevice` and `GPUQueue`.

use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::{Arc, Mutex},
};

use crate::{
    canvas::CanvasEntry,
    convert::FEATURES,
    ctx::{Ctx, Out, array_items, prop_bool, prop_string, set_data, set_number, set_string},
    resources::BufferEntry,
};

/// `GPUAdapter`.
pub(crate) struct AdapterEntry {
    pub(crate) adapter: wgpu::Adapter,
    /// Set once a device was created from it (an adapter serves one device).
    pub(crate) used: Cell<bool>,
}

/// `GPUDevice`.
pub(crate) struct DeviceEntry {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) error_scopes: RefCell<Vec<wgpu::ErrorScopeGuard>>,
    /// Canvas contexts configured with this device. A queue submit marks the
    /// ones that already handed out their current texture as drawn.
    pub(crate) canvases: RefCell<Vec<Weak<CanvasEntry>>>,
    pub(crate) destroyed: Cell<bool>,
    /// The window renderer's device (see `adapter_request_device`). Canvas
    /// textures on it can be shown by the window without a read-back.
    pub(crate) shared: bool,
    /// Built at the first layer present on this device.
    pub(crate) layer_pass: RefCell<Option<crate::layer_pass::LayerPass>>,
}

impl DeviceEntry {
    /// Block until the GPU has finished all submitted work.
    pub(crate) fn wait_idle(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

/// `GPUQueue`.
pub(crate) struct QueueEntry {
    pub(crate) device: Rc<DeviceEntry>,
}

thread_local! {
    static INSTANCE: RefCell<Option<wgpu::Instance>> = const { RefCell::new(None) };
}

/// The process-wide wgpu instance (created on first use).
fn instance() -> wgpu::Instance {
    INSTANCE.with(|slot| {
        slot.borrow_mut()
            .get_or_insert_with(wgpu::Instance::default)
            .clone()
    })
}

// --- GPU ---------------------------------------------------------------

pub(crate) fn gpu_request_adapter<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Ok(options) = c.dictionary(0) else {
        return Out::Fail;
    };
    let mut power_preference = wgpu::PowerPreference::None;
    let mut force_fallback_adapter = false;
    if let Some(options) = options {
        match prop_string(c.scope, options, "powerPreference").as_deref() {
            Some("low-power") => power_preference = wgpu::PowerPreference::LowPower,
            Some("high-performance") => power_preference = wgpu::PowerPreference::HighPerformance,
            _ => {}
        }
        force_fallback_adapter = prop_bool(c.scope, options, "forceFallbackAdapter").unwrap_or(false);
    }
    let adapter = pollster::block_on(instance().request_adapter(&wgpu::RequestAdapterOptions {
        power_preference,
        force_fallback_adapter,
        compatible_surface: None,
    }));
    let value: v8::Local<'s, v8::Value> = match adapter {
        Ok(adapter) => {
            let info = adapter.get_info();
            tracing::info!(
                target: "aries_webgpu",
                name = %info.name,
                backend = ?info.backend,
                "WebGPU adapter"
            );
            let features = adapter.features();
            let limits = adapter.limits();
            let fallback = matches!(info.device_type, wgpu::DeviceType::Cpu);
            let Some(object) = c.wrap(
                "GPUAdapter",
                None,
                AdapterEntry { adapter, used: Cell::new(false) },
            ) else {
                return Out::Fail;
            };
            let features = features_set(c, features);
            set_data(c.scope, object, "features", features.into());
            let limits = limits_object(c, &limits);
            set_data(c.scope, object, "limits", limits.into());
            let info = info_object(c, &info);
            set_data(c.scope, object, "info", info.into());
            let fallback = v8::Boolean::new(c.scope, fallback);
            set_data(c.scope, object, "isFallbackAdapter", fallback.into());
            object.into()
        }
        Err(_) => v8::null(c.scope).into(),
    };
    c.resolved(value)
}

pub(crate) fn gpu_preferred_canvas_format<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    // Linux surfaces prefer BGRA; the canvas path here supports both orders.
    let value = c.text("bgra8unorm");
    Out::Value(value)
}

// --- GPUAdapter ----------------------------------------------------------

fn vendor_name(vendor: u32) -> &'static str {
    match vendor {
        0x10DE => "nvidia",
        0x1002 | 0x1022 => "amd",
        0x8086 | 0x8087 => "intel",
        0x13B5 => "arm",
        0x5143 => "qualcomm",
        0x106B => "apple",
        0x1AE0 => "google",
        _ => "",
    }
}

fn info_object<'s>(c: &mut Ctx<'_, 's, '_>, info: &wgpu::AdapterInfo) -> v8::Local<'s, v8::Object> {
    let object = v8::Object::new(c.scope);
    set_string(c.scope, object, "vendor", vendor_name(info.vendor));
    set_string(c.scope, object, "architecture", "");
    set_string(c.scope, object, "device", &format!("0x{:04x}", info.device));
    set_string(c.scope, object, "description", &info.name);
    set_number(c.scope, object, "subgroupMinSize", 4.0);
    set_number(c.scope, object, "subgroupMaxSize", 128.0);
    let fallback = v8::Boolean::new(c.scope, matches!(info.device_type, wgpu::DeviceType::Cpu));
    set_data(c.scope, object, "isFallbackAdapter", fallback.into());
    object
}

fn features_set<'s>(c: &mut Ctx<'_, 's, '_>, features: wgpu::Features) -> v8::Local<'s, v8::Set> {
    let set = v8::Set::new(c.scope);
    for (name, flag) in FEATURES {
        if features.contains(*flag)
            && let Some(name) = v8::String::new(c.scope, name)
        {
            let _ = set.add(c.scope, name.into());
        }
    }
    set
}

fn limits_object<'s>(c: &mut Ctx<'_, 's, '_>, limits: &wgpu::Limits) -> v8::Local<'s, v8::Object> {
    let object = v8::Object::new(c.scope);
    let numbers: [(&str, f64); 31] = [
        ("maxTextureDimension1D", f64::from(limits.max_texture_dimension_1d)),
        ("maxTextureDimension2D", f64::from(limits.max_texture_dimension_2d)),
        ("maxTextureDimension3D", f64::from(limits.max_texture_dimension_3d)),
        ("maxTextureArrayLayers", f64::from(limits.max_texture_array_layers)),
        ("maxBindGroups", f64::from(limits.max_bind_groups)),
        ("maxBindGroupsPlusVertexBuffers", f64::from(limits.max_bind_groups + limits.max_vertex_buffers)),
        ("maxBindingsPerBindGroup", f64::from(limits.max_bindings_per_bind_group)),
        ("maxDynamicUniformBuffersPerPipelineLayout", f64::from(limits.max_dynamic_uniform_buffers_per_pipeline_layout)),
        ("maxDynamicStorageBuffersPerPipelineLayout", f64::from(limits.max_dynamic_storage_buffers_per_pipeline_layout)),
        ("maxSampledTexturesPerShaderStage", f64::from(limits.max_sampled_textures_per_shader_stage)),
        ("maxSamplersPerShaderStage", f64::from(limits.max_samplers_per_shader_stage)),
        ("maxStorageBuffersPerShaderStage", f64::from(limits.max_storage_buffers_per_shader_stage)),
        ("maxStorageTexturesPerShaderStage", f64::from(limits.max_storage_textures_per_shader_stage)),
        ("maxUniformBuffersPerShaderStage", f64::from(limits.max_uniform_buffers_per_shader_stage)),
        ("maxUniformBufferBindingSize", limits.max_uniform_buffer_binding_size as f64),
        ("maxStorageBufferBindingSize", limits.max_storage_buffer_binding_size as f64),
        ("minUniformBufferOffsetAlignment", f64::from(limits.min_uniform_buffer_offset_alignment)),
        ("minStorageBufferOffsetAlignment", f64::from(limits.min_storage_buffer_offset_alignment)),
        ("maxVertexBuffers", f64::from(limits.max_vertex_buffers)),
        ("maxBufferSize", limits.max_buffer_size as f64),
        ("maxVertexAttributes", f64::from(limits.max_vertex_attributes)),
        ("maxVertexBufferArrayStride", f64::from(limits.max_vertex_buffer_array_stride)),
        ("maxInterStageShaderVariables", f64::from(limits.max_inter_stage_shader_variables)),
        ("maxColorAttachments", f64::from(limits.max_color_attachments)),
        ("maxColorAttachmentBytesPerSample", f64::from(limits.max_color_attachment_bytes_per_sample)),
        ("maxComputeWorkgroupStorageSize", f64::from(limits.max_compute_workgroup_storage_size)),
        ("maxComputeInvocationsPerWorkgroup", f64::from(limits.max_compute_invocations_per_workgroup)),
        ("maxComputeWorkgroupSizeX", f64::from(limits.max_compute_workgroup_size_x)),
        ("maxComputeWorkgroupSizeY", f64::from(limits.max_compute_workgroup_size_y)),
        ("maxComputeWorkgroupSizeZ", f64::from(limits.max_compute_workgroup_size_z)),
        ("maxComputeWorkgroupsPerDimension", f64::from(limits.max_compute_workgroups_per_dimension)),
    ];
    for (name, value) in numbers {
        set_number(c.scope, object, name, value);
    }
    object
}

pub(crate) fn adapter_request_device<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(adapter) = c.entry::<AdapterEntry>() else {
        return Out::Fail;
    };
    let Ok(descriptor) = c.dictionary(0) else {
        return Out::Fail;
    };
    let mut required_features = wgpu::Features::empty();
    let mut label = None;
    if let Some(descriptor) = descriptor {
        label = prop_string(c.scope, descriptor, "label").filter(|text| !text.is_empty());
        if let Some(list) = crate::ctx::prop(c.scope, descriptor, "requiredFeatures")
            && let Some(items) = array_items(c.scope, list)
        {
            for item in items {
                let name = item
                    .to_string(c.scope)
                    .map(|text| text.to_rust_string_lossy(c.scope))
                    .unwrap_or_default();
                match FEATURES.iter().find(|(known, _)| *known == name) {
                    Some((_, flag)) if adapter.adapter.features().contains(*flag) => {
                        required_features |= *flag;
                    }
                    _ => {
                        return c.rejected("OperationError", &format!("Unsupported feature '{name}'."));
                    }
                }
            }
        }
    }
    if adapter.used.replace(true) {
        return c.rejected("InvalidStateError", "The adapter was already used to create a device.");
    }
    // Hand the device everything the adapter can do. WebGPU only guarantees
    // the limits a page asked for; extra headroom never breaks a valid page
    // and saves reading every requested limit.
    let mut limits = adapter.adapter.limits();
    // Zero-copy layers: when the window renderer's own device has every
    // feature the page asked for, the page renders on that device. Its canvas
    // textures can then be drawn by the window directly, without a read-back.
    // The page sees the limits the shared device really has.
    let shared = aries_gpu_layer::shared_gpu()
        .filter(|gpu| gpu.device.features().contains(required_features));
    let (device, queue, is_shared) = if let Some(gpu) = shared {
        limits = gpu.device.limits();
        ((*gpu.device).clone(), (*gpu.queue).clone(), true)
    } else {
        let result = pollster::block_on(adapter.adapter.request_device(&wgpu::DeviceDescriptor {
            label: label.as_deref(),
            required_features,
            required_limits: limits.clone(),
            ..Default::default()
        }));
        match result {
            Ok((device, queue)) => {
                // Errors never panic: they go to error scopes or the log.
                device.on_uncaptured_error(Arc::new(|error: wgpu::Error| {
                    tracing::warn!(target: "aries_webgpu", %error, "uncaptured WebGPU error");
                }));
                (device, queue, false)
            }
            Err(error) => return c.rejected("OperationError", &format!("requestDevice failed: {error}")),
        }
    };
    let features = device.features();
    let entry = Rc::new(DeviceEntry {
        device,
        queue,
        error_scopes: RefCell::new(Vec::new()),
        canvases: RefCell::new(Vec::new()),
        destroyed: Cell::new(false),
        shared: is_shared,
        layer_pass: RefCell::new(None),
    });
    let Some(queue_object) = c.wrap("GPUQueue", None, QueueEntry { device: entry.clone() }) else {
        return Out::Fail;
    };
    let Some(object) = c.wrap("GPUDevice", label, DeviceHandle(entry)) else {
        return Out::Fail;
    };
    set_data(c.scope, object, "queue", queue_object.into());
    let features = features_set(c, features);
    set_data(c.scope, object, "features", features.into());
    let limits = limits_object(c, &limits);
    set_data(c.scope, object, "limits", limits.into());
    let info = info_object(c, &adapter.adapter.get_info());
    set_data(c.scope, object, "adapterInfo", info.into());
    // `lost` stays pending until destroy().
    if let Some(resolver) = v8::PromiseResolver::new(c.scope) {
        let promise = resolver.get_promise(c.scope);
        set_data(c.scope, object, "lost", promise.into());
        aries_v8_util::set_private_value(c.scope, object, LOST_RESOLVER_SLOT, resolver.into());
    }
    c.resolved(object.into())
}

pub(crate) fn adapter_request_adapter_info<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(adapter) = c.entry::<AdapterEntry>() else {
        return Out::Fail;
    };
    let info = info_object(c, &adapter.adapter.get_info());
    c.resolved(info.into())
}

// --- GPUDevice ----------------------------------------------------------------

/// `GPUDevice` wrapper payload (distinct from `DeviceEntry` so the same
/// device is never registered twice under one id).
pub(crate) struct DeviceHandle(pub(crate) Rc<DeviceEntry>);

const LOST_RESOLVER_SLOT: &str = "__ariesGpuLostResolver";

/// Resolve the device from `this`.
pub(crate) fn this_device<'s>(c: &mut Ctx<'_, 's, '_>) -> Option<Rc<DeviceEntry>> {
    c.entry::<DeviceHandle>().map(|handle| handle.0.clone())
}

/// Resolve the device from argument `index` (a `GPUDevice`).
pub(crate) fn arg_device<'s>(c: &mut Ctx<'_, 's, '_>, index: i32) -> Option<Rc<DeviceEntry>> {
    c.arg_entry::<DeviceHandle>(index, "GPUDevice").map(|handle| handle.0.clone())
}

pub(crate) fn device_destroy<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    if !device.destroyed.replace(true) {
        // The shared device belongs to the window renderer: only unshared
        // devices may really be destroyed.
        if !device.shared {
            device.device.destroy();
        }
        if let Some(resolver) = aries_v8_util::get_private_value(c.scope, c.this, LOST_RESOLVER_SLOT)
            && resolver.is_object()
        {
            // SAFETY: only the PromiseResolver made in `create_device` is ever
            // stored under LOST_RESOLVER_SLOT, and it is an object.
            let resolver = unsafe { v8::Local::<v8::PromiseResolver>::cast_unchecked(resolver) };
            let info = v8::Object::new(c.scope);
            set_string(c.scope, info, "reason", "destroyed");
            set_string(c.scope, info, "message", "Device was destroyed.");
            let _ = resolver.resolve(c.scope, info.into());
        }
    }
    Out::Undefined
}

pub(crate) fn device_push_error_scope<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let filter = match c.string(0).as_str() {
        "validation" => wgpu::ErrorFilter::Validation,
        "out-of-memory" => wgpu::ErrorFilter::OutOfMemory,
        "internal" => wgpu::ErrorFilter::Internal,
        other => return c.throw_type(&format!("'{other}' is not a valid GPUErrorFilter.")),
    };
    let guard = device.device.push_error_scope(filter);
    device.error_scopes.borrow_mut().push(guard);
    Out::Undefined
}

pub(crate) fn device_pop_error_scope<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(device) = this_device(c) else {
        return Out::Fail;
    };
    let guard = device.error_scopes.borrow_mut().pop();
    let Some(guard) = guard else {
        return c.rejected("OperationError", "There is no error scope to pop.");
    };
    let error = pollster::block_on(guard.pop());
    let value: v8::Local<'s, v8::Value> = match error {
        None => v8::null(c.scope).into(),
        Some(error) => {
            let (class, message) = match &error {
                wgpu::Error::OutOfMemory { .. } => ("GPUOutOfMemoryError", "Out of memory.".to_owned()),
                wgpu::Error::Validation { description, .. } => ("GPUValidationError", description.clone()),
                wgpu::Error::Internal { description, .. } => ("GPUInternalError", description.clone()),
            };
            match c.wrap(class, None, ()) {
                Some(object) => {
                    set_string(c.scope, object, "message", &message);
                    object.into()
                }
                None => v8::null(c.scope).into(),
            }
        }
    };
    c.resolved(value)
}

/// `device.createBuffer` and friends live in `resources`/`pipelines`; the
/// device-level helpers below are shared by them.
pub(crate) fn label_of<'s>(c: &mut Ctx<'_, 's, '_>, descriptor: Option<v8::Local<'s, v8::Object>>) -> Option<String> {
    let descriptor = descriptor?;
    prop_string(c.scope, descriptor, "label").filter(|text| !text.is_empty())
}

// --- GPUQueue ------------------------------------------------------------------

pub(crate) fn queue_submit<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(queue) = c.entry::<QueueEntry>() else {
        return Out::Fail;
    };
    let argument = c.arg(0);
    let Some(list) = array_items(c.scope, argument) else {
        return c.throw_type("submit() expects a sequence of GPUCommandBuffer.");
    };
    let mut buffers = Vec::with_capacity(list.len());
    for item in list {
        let Some(entry) = crate::ctx::entry_of::<crate::encoders::CommandBufferEntry>(c.scope, item) else {
            return c.throw_type("submit() expects GPUCommandBuffer items.");
        };
        if let Some(buffer) = entry.buffer.borrow_mut().take() {
            buffers.push(buffer);
        }
    }
    queue.device.queue.submit(buffers);
    // Canvases that were drawn into now hold a new frame.
    for canvas in queue.device.canvases.borrow().iter().filter_map(Weak::upgrade) {
        canvas.note_submit();
    }
    Out::Undefined
}

pub(crate) fn queue_on_submitted_work_done<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(queue) = c.entry::<QueueEntry>() else {
        return Out::Fail;
    };
    let done = Arc::new(Mutex::new(false));
    let flag = done.clone();
    queue.device.queue.on_submitted_work_done(move || {
        if let Ok(mut flag) = flag.lock() {
            *flag = true;
        }
    });
    queue.device.wait_idle();
    let undefined = v8::undefined(c.scope).into();
    c.resolved(undefined)
}

/// `queue.writeBuffer(buffer, bufferOffset, data, dataOffset?, size?)`.
pub(crate) fn queue_write_buffer<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(queue) = c.entry::<QueueEntry>() else {
        return Out::Fail;
    };
    let Some(buffer) = c.arg_entry::<BufferEntry>(0, "GPUBuffer") else {
        return Out::Fail;
    };
    let offset = c.number(1).max(0.0) as u64;
    let Some((bytes, element)) = crate::resources::source_bytes(c, 2) else {
        return c.throw_type("writeBuffer() expects an ArrayBuffer or a view as data.");
    };
    // dataOffset and size are in elements for typed arrays, bytes otherwise.
    let data_offset = if c.argc() > 3 { (c.number(3).max(0.0) as usize).saturating_mul(element) } else { 0 };
    let size = if c.argc() > 4 && !c.arg(4).is_undefined() {
        (c.number(4).max(0.0) as usize).saturating_mul(element)
    } else {
        bytes.len().saturating_sub(data_offset)
    };
    let Some(end) = data_offset.checked_add(size).filter(|end| *end <= bytes.len()) else {
        return Out::Fail;
    };
    queue.device.queue.write_buffer(&buffer.buffer, offset, &bytes[data_offset..end]);
    Out::Undefined
}

/// `queue.writeTexture(destination, data, dataLayout, size)`.
pub(crate) fn queue_write_texture<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(queue) = c.entry::<QueueEntry>() else {
        return Out::Fail;
    };
    let Ok(Some(destination)) = c.dictionary(0) else {
        return c.throw_type("writeTexture() expects a GPUTexelCopyTextureInfo.");
    };
    let Some(copy) = crate::resources::texture_copy(c, destination) else {
        return Out::Fail;
    };
    let Some((bytes, _)) = crate::resources::source_bytes(c, 1) else {
        return c.throw_type("writeTexture() expects an ArrayBuffer or a view as data.");
    };
    let Ok(Some(layout)) = c.dictionary(2) else {
        return c.throw_type("writeTexture() expects a GPUTexelCopyBufferLayout.");
    };
    let layout = crate::resources::buffer_layout(c, layout);
    let size = c.arg(3);
    let Some(size) = crate::resources::extent(c, size) else {
        return Out::Fail;
    };
    let offset = layout.offset as usize;
    if offset > bytes.len() {
        return Out::Fail;
    }
    queue.device.queue.write_texture(
        copy.as_wgpu(),
        &bytes[offset..],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: layout.bytes_per_row,
            rows_per_image: layout.rows_per_image,
        },
        size,
    );
    Out::Undefined
}
