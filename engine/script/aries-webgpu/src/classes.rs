//! The WebGPU class table: constructors, prototypes, global constants and the
//! dispatcher that routes a script call to the Rust method behind it.

use aries_v8_util::{callback_data_index, get_private_value, set_private_value, throw_type_error};

use crate::{
    adapter::{
        adapter_request_adapter_info, adapter_request_device, device_destroy, device_pop_error_scope,
        device_push_error_scope, gpu_preferred_canvas_format, gpu_request_adapter, queue_on_submitted_work_done,
        queue_submit, queue_write_buffer, queue_write_texture,
    },
    canvas::{
        context_configure, context_get_configuration, context_get_current_texture, context_unconfigure,
    },
    ctx::{Ctx, Method, Out, set_data},
    encoders::*,
    pipelines::*,
    resources::{
        buffer_destroy, buffer_get_mapped_range, buffer_map_async, buffer_unmap, device_create_buffer,
        device_create_sampler, device_create_texture, texture_create_view, texture_destroy,
    },
};

/// Private slot on the global holding the table of class prototypes.
const CLASSES_SLOT: &str = "__ariesGpuClasses";
/// Private slot on the global holding the `GPU` object behind `navigator.gpu`.
const GPU_OBJECT_SLOT: &str = "__ariesGpuObject";

pub(crate) struct MethodDef {
    name: &'static str,
    length: i32,
    function: Method,
}

const fn m(name: &'static str, length: i32, function: Method) -> MethodDef {
    MethodDef { name, length, function }
}

pub(crate) struct ClassDef {
    name: &'static str,
    methods: &'static [MethodDef],
}

fn not_supported<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    aries_v8_util::throw_dom_exception(c.scope, "NotSupportedError", "This WebGPU feature is not supported in Aries yet.");
    Out::Fail
}

/// Event target methods of `GPUDevice`: accepted and ignored. Uncaptured
/// errors are logged instead of dispatched as events.
fn event_target_noop<'s>(_c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    Out::Undefined
}

fn event_target_dispatch<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    Out::Value(v8::Boolean::new(c.scope, true).into())
}

static CLASSES: &[ClassDef] = &[
    ClassDef {
        name: "GPU",
        methods: &[
            m("requestAdapter", 0, gpu_request_adapter),
            m("getPreferredCanvasFormat", 0, gpu_preferred_canvas_format),
        ],
    },
    ClassDef {
        name: "GPUAdapter",
        methods: &[
            m("requestDevice", 0, adapter_request_device),
            m("requestAdapterInfo", 0, adapter_request_adapter_info),
        ],
    },
    ClassDef {
        name: "GPUDevice",
        methods: &[
            m("destroy", 0, device_destroy),
            m("createBuffer", 1, device_create_buffer),
            m("createTexture", 1, device_create_texture),
            m("createSampler", 0, device_create_sampler),
            m("createBindGroupLayout", 1, device_create_bind_group_layout),
            m("createPipelineLayout", 1, device_create_pipeline_layout),
            m("createBindGroup", 1, device_create_bind_group),
            m("createShaderModule", 1, device_create_shader_module),
            m("createComputePipeline", 1, device_create_compute_pipeline),
            m("createRenderPipeline", 1, device_create_render_pipeline),
            m("createComputePipelineAsync", 1, device_create_compute_pipeline_async),
            m("createRenderPipelineAsync", 1, device_create_render_pipeline_async),
            m("createCommandEncoder", 0, device_create_command_encoder),
            m("createQuerySet", 1, not_supported),
            m("createRenderBundleEncoder", 1, not_supported),
            m("importExternalTexture", 1, not_supported),
            m("pushErrorScope", 1, device_push_error_scope),
            m("popErrorScope", 0, device_pop_error_scope),
            m("addEventListener", 2, event_target_noop),
            m("removeEventListener", 2, event_target_noop),
            m("dispatchEvent", 1, event_target_dispatch),
        ],
    },
    ClassDef {
        name: "GPUQueue",
        methods: &[
            m("submit", 1, queue_submit),
            m("writeBuffer", 3, queue_write_buffer),
            m("writeTexture", 4, queue_write_texture),
            m("onSubmittedWorkDone", 0, queue_on_submitted_work_done),
            m("copyExternalImageToTexture", 3, not_supported),
        ],
    },
    ClassDef {
        name: "GPUBuffer",
        methods: &[
            m("mapAsync", 1, buffer_map_async),
            m("getMappedRange", 0, buffer_get_mapped_range),
            m("unmap", 0, buffer_unmap),
            m("destroy", 0, buffer_destroy),
        ],
    },
    ClassDef {
        name: "GPUTexture",
        methods: &[m("createView", 0, texture_create_view), m("destroy", 0, texture_destroy)],
    },
    ClassDef { name: "GPUTextureView", methods: &[] },
    ClassDef { name: "GPUSampler", methods: &[] },
    ClassDef { name: "GPUBindGroupLayout", methods: &[] },
    ClassDef { name: "GPUPipelineLayout", methods: &[] },
    ClassDef { name: "GPUBindGroup", methods: &[] },
    ClassDef { name: "GPUCommandBuffer", methods: &[] },
    ClassDef {
        name: "GPUShaderModule",
        methods: &[m("getCompilationInfo", 0, shader_get_compilation_info)],
    },
    ClassDef {
        name: "GPUComputePipeline",
        methods: &[m("getBindGroupLayout", 1, compute_pipeline_get_bind_group_layout)],
    },
    ClassDef {
        name: "GPURenderPipeline",
        methods: &[m("getBindGroupLayout", 1, render_pipeline_get_bind_group_layout)],
    },
    ClassDef {
        name: "GPUCommandEncoder",
        methods: &[
            m("beginComputePass", 0, encoder_begin_compute_pass),
            m("beginRenderPass", 1, encoder_begin_render_pass),
            m("copyBufferToBuffer", 3, encoder_copy_buffer_to_buffer),
            m("copyBufferToTexture", 3, encoder_copy_buffer_to_texture),
            m("copyTextureToBuffer", 3, encoder_copy_texture_to_buffer),
            m("copyTextureToTexture", 3, encoder_copy_texture_to_texture),
            m("clearBuffer", 1, encoder_clear_buffer),
            m("finish", 0, encoder_finish),
            m("pushDebugGroup", 1, noop),
            m("popDebugGroup", 0, noop),
            m("insertDebugMarker", 1, noop),
        ],
    },
    ClassDef {
        name: "GPUComputePassEncoder",
        methods: &[
            m("setPipeline", 1, compute_set_pipeline),
            m("setBindGroup", 2, compute_set_bind_group),
            m("dispatchWorkgroups", 1, compute_dispatch),
            m("dispatchWorkgroupsIndirect", 2, compute_dispatch_indirect),
            m("end", 0, compute_end),
            m("pushDebugGroup", 1, noop),
            m("popDebugGroup", 0, noop),
            m("insertDebugMarker", 1, noop),
        ],
    },
    ClassDef {
        name: "GPURenderPassEncoder",
        methods: &[
            m("setPipeline", 1, render_set_pipeline),
            m("setBindGroup", 2, render_set_bind_group),
            m("setVertexBuffer", 2, render_set_vertex_buffer),
            m("setIndexBuffer", 2, render_set_index_buffer),
            m("draw", 1, render_draw),
            m("drawIndexed", 1, render_draw_indexed),
            m("drawIndirect", 2, render_draw_indirect),
            m("drawIndexedIndirect", 2, render_draw_indexed_indirect),
            m("setViewport", 6, render_set_viewport),
            m("setScissorRect", 4, render_set_scissor_rect),
            m("setBlendConstant", 1, render_set_blend_constant),
            m("setStencilReference", 1, render_set_stencil_reference),
            m("end", 0, render_end),
            m("pushDebugGroup", 1, noop),
            m("popDebugGroup", 0, noop),
            m("insertDebugMarker", 1, noop),
        ],
    },
    ClassDef {
        name: "GPUCanvasContext",
        methods: &[
            m("configure", 1, context_configure),
            m("unconfigure", 0, context_unconfigure),
            m("getCurrentTexture", 0, context_get_current_texture),
            m("getConfiguration", 0, context_get_configuration),
        ],
    },
    // Error objects: created by popErrorScope, constructible by pages.
    ClassDef { name: "GPUValidationError", methods: &[] },
    ClassDef { name: "GPUOutOfMemoryError", methods: &[] },
    ClassDef { name: "GPUInternalError", methods: &[] },
];

/// Bit-flag namespaces (`GPUBufferUsage.STORAGE`, ...).
const NAMESPACES: &[(&str, &[(&str, u32)])] = &[
    (
        "GPUBufferUsage",
        &[
            ("MAP_READ", 1),
            ("MAP_WRITE", 2),
            ("COPY_SRC", 4),
            ("COPY_DST", 8),
            ("INDEX", 16),
            ("VERTEX", 32),
            ("UNIFORM", 64),
            ("STORAGE", 128),
            ("INDIRECT", 256),
            ("QUERY_RESOLVE", 512),
        ],
    ),
    (
        "GPUTextureUsage",
        &[
            ("COPY_SRC", 1),
            ("COPY_DST", 2),
            ("TEXTURE_BINDING", 4),
            ("STORAGE_BINDING", 8),
            ("RENDER_ATTACHMENT", 16),
        ],
    ),
    ("GPUShaderStage", &[("VERTEX", 1), ("FRAGMENT", 2), ("COMPUTE", 4)]),
    ("GPUMapMode", &[("READ", 1), ("WRITE", 2)]),
    ("GPUColorWrite", &[("RED", 1), ("GREEN", 2), ("BLUE", 4), ("ALPHA", 8), ("ALL", 15)]),
];

fn illegal_constructor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    throw_type_error(scope, "Illegal constructor");
}

/// `new GPUValidationError(message)` and the other error classes.
fn error_constructor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    if !args.is_construct_call() {
        throw_type_error(scope, "Please use the 'new' operator.");
        return;
    }
    let text = args.get(0).to_string(scope);
    let message: v8::Local<'s, v8::Value> = match text {
        Some(text) => text.into(),
        None => v8::String::empty(scope).into(),
    };
    set_data(scope, args.this(), "message", message);
    rv.set(args.this().into());
}

fn dispatch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some(code) = callback_data_index(scope, &args) else {
        return;
    };
    let (class, method) = (code >> 8, code & 0xFF);
    let Some(definition) = CLASSES.get(class).and_then(|class| class.methods.get(method)) else {
        return;
    };
    let this = args.this();
    let mut context = Ctx { scope, args: &args, this };
    match (definition.function)(&mut context) {
        Out::Undefined => rv.set_undefined(),
        Out::Value(value) => rv.set(value),
        Out::Fail => {}
    }
}

/// Define the `GPU*` constructors and flag namespaces on the current
/// context's global object (once per context).
pub fn install<'s>(scope: &mut v8::PinScope<'s, '_>) {
    ensure_installed(scope);
}

pub(crate) fn ensure_installed<'s>(scope: &mut v8::PinScope<'s, '_>) {
    let global = scope.get_current_context().global(scope);
    if get_private_value(scope, global, CLASSES_SLOT).is_some() {
        return;
    }
    let registry = v8::Object::new(scope);
    // Mark as installed first so a failure part way cannot recurse.
    set_private_value(scope, global, CLASSES_SLOT, registry.into());
    for (class_index, class) in CLASSES.iter().enumerate() {
        let constructor = if class.name.ends_with("Error") {
            v8::Function::builder(error_constructor).length(1).build(scope)
        } else {
            v8::Function::builder(illegal_constructor).length(0).build(scope)
        };
        let Some(constructor) = constructor else {
            continue;
        };
        let Some(name) = v8::String::new(scope, class.name) else {
            continue;
        };
        constructor.set_name(name);
        // The constructor's own prototype object receives the methods.
        let Some(prototype_key) = v8::String::new(scope, "prototype") else {
            continue;
        };
        let Some(prototype) = constructor
            .get(scope, prototype_key.into())
            .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
        else {
            continue;
        };
        for (method_index, method) in class.methods.iter().enumerate() {
            let data = v8::Integer::new(scope, ((class_index << 8) | method_index) as i32);
            let Some(function) = v8::Function::builder(dispatch)
                .data(data.into())
                .length(method.length)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            else {
                continue;
            };
            if let Some(key) = v8::String::new(scope, method.name) {
                function.set_name(key);
                let _ = prototype.define_own_property(
                    scope,
                    key.into(),
                    function.into(),
                    v8::PropertyAttribute::DONT_ENUM,
                );
            }
        }
        let tag = v8::Symbol::get_to_string_tag(scope);
        let _ = prototype.define_own_property(
            scope,
            tag.into(),
            name.into(),
            v8::PropertyAttribute::DONT_ENUM | v8::PropertyAttribute::READ_ONLY,
        );
        // The wrapper factory looks prototypes up by class name.
        if let Some(key) = v8::String::new(scope, class.name) {
            let _ = registry.create_data_property(scope, key.into(), prototype.into());
            let _ = global.define_own_property(scope, key.into(), constructor.into(), v8::PropertyAttribute::DONT_ENUM);
        }
    }
    for (namespace, values) in NAMESPACES {
        let object = v8::Object::new(scope);
        for (name, value) in *values {
            if let Some(key) = v8::String::new(scope, name) {
                let value = v8::Number::new(scope, f64::from(*value));
                let _ = object.define_own_property(
                    scope,
                    key.into(),
                    value.into(),
                    v8::PropertyAttribute::READ_ONLY | v8::PropertyAttribute::DONT_DELETE,
                );
            }
        }
        if let Some(key) = v8::String::new(scope, namespace) {
            let _ = global.define_own_property(scope, key.into(), object.into(), v8::PropertyAttribute::DONT_ENUM);
        }
    }
}

/// The prototype of a WebGPU class in the current context.
pub(crate) fn prototype<'s>(scope: &mut v8::PinScope<'s, '_>, class: &str) -> Option<v8::Local<'s, v8::Object>> {
    ensure_installed(scope);
    let global = scope.get_current_context().global(scope);
    let registry = v8::Local::<v8::Object>::try_from(get_private_value(scope, global, CLASSES_SLOT)?).ok()?;
    let key = v8::String::new(scope, class)?;
    v8::Local::<v8::Object>::try_from(registry.get(scope, key.into())?).ok()
}

/// The `GPU` object behind `navigator.gpu` (one per context).
pub fn navigator_gpu<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<v8::Local<'s, v8::Value>> {
    ensure_installed(scope);
    let global = scope.get_current_context().global(scope);
    if let Some(existing) = get_private_value(scope, global, GPU_OBJECT_SLOT) {
        return Some(existing);
    }
    let object = crate::ctx::wrap(scope, "GPU", None, ())?;
    // WGSL language extensions Aries' WGSL front end (naga) supports.
    let features = v8::Set::new(scope);
    for name in [
        "readonly_and_readwrite_storage_textures",
        "packed_4x8_integer_dot_product",
        "unrestricted_pointer_parameters",
        "pointer_composite_access",
    ] {
        if let Some(name) = v8::String::new(scope, name) {
            let _ = features.add(scope, name.into());
        }
    }
    set_data(scope, object, "wgslLanguageFeatures", features.into());
    set_private_value(scope, global, GPU_OBJECT_SLOT, object.into());
    Some(object.into())
}
