//! WebGL 1 and 2 for Aries.
//!
//! Every `WebGLRenderingContext` / `WebGL2RenderingContext` owns a real
//! OpenGL ES 3 context (see the `aries-webgl` crate). A script call goes
//! through one dispatcher: it finds the context state from the receiver,
//! makes the GL context current, runs the method, and tells the host when
//! the canvas picture changed. The host pulls the finished frame lazily when
//! it paints (`PageScriptHost::canvas_pixels_for_layout`), so a page that
//! draws many times per frame pays for one read-back, not many.
//!
//! Known limits, kept honest here rather than hidden:
//! - The frame is read back to system memory (see `aries_webgl::GlContext::read_frame`
//!   for where a zero-copy path would plug in).
//! - GL objects are freed when the page deletes them or when the context is
//!   evicted/lost; JavaScript garbage collection alone does not free them.
//! - `HTMLVideoElement` is not accepted as a texture source yet.
//! - `webglcontextcreationerror` is not fired; a failed creation returns null.

mod call;
mod extensions;
mod methods_gl;
mod methods_obj;
mod methods_tex;
mod params;
mod state;

use std::rc::Rc;

use aries_webgl::{ContextAttributes, GlContext};
pub(crate) use aries_webapi::webgl::{
    build_webgl_context_object, build_webgl2_context_object,
    webgl_debug_renderer_info_constructor_callback, webgl_lose_context_constructor_callback,
    webgl_rendering_context_constructor_callback,
};

use self::call::{Call, Ret};
use self::state::{CANVAS_GL_SLOT, CTX_SLOT, WebGlState};
use super::backing_store::{
    canvas_like_dimensions, canvas_owner_from_context, html_canvas_identity,
    with_canvas_like_pixels_mut,
};
use crate::context_bootstrap::{GpuFrame, GpuFrameSource};
use crate::util::{
    callback_data_index_value, get_private_value, set_private_value, throw_type_error, v8_string,
    v8str,
};

pub(super) type MethodFn = for<'a, 's, 'i> fn(&mut Call<'a, 's, 'i>) -> Ret<'s>;

struct Method {
    name: &'static str,
    length: i32,
    webgl2_only: bool,
    works_when_lost: bool,
    function: MethodFn,
}

const fn m(name: &'static str, length: i32, function: MethodFn) -> Method {
    Method { name, length, webgl2_only: false, works_when_lost: false, function }
}

/// WebGL 2 only.
const fn m2(name: &'static str, length: i32, function: MethodFn) -> Method {
    Method { name, length, webgl2_only: true, works_when_lost: false, function }
}

/// Usable while the context is lost.
const fn ml(name: &'static str, length: i32, function: MethodFn) -> Method {
    Method { name, length, webgl2_only: false, works_when_lost: true, function }
}

use self::extensions::{get_extension, get_supported_extensions};
use self::methods_gl::*;
use self::methods_obj::*;
use self::methods_tex::*;
use self::params::*;

static METHODS: &[Method] = &[
    // State
    m("activeTexture", 1, active_texture),
    m("blendColor", 4, blend_color),
    m("blendEquation", 1, blend_equation),
    m("blendEquationSeparate", 2, blend_equation_separate),
    m("blendFunc", 2, blend_func),
    m("blendFuncSeparate", 4, blend_func_separate),
    m("clearColor", 4, clear_color),
    m("clearDepth", 1, clear_depth),
    m("clearStencil", 1, clear_stencil),
    m("colorMask", 4, color_mask),
    m("cullFace", 1, cull_face),
    m("depthFunc", 1, depth_func),
    m("depthMask", 1, depth_mask),
    m("depthRange", 2, depth_range),
    m("disable", 1, disable),
    m("enable", 1, enable),
    m("frontFace", 1, front_face),
    m("hint", 2, hint),
    m("lineWidth", 1, line_width),
    m("pixelStorei", 2, pixel_store_i),
    m("polygonOffset", 2, polygon_offset),
    m("sampleCoverage", 2, sample_coverage),
    m("scissor", 4, scissor),
    m("stencilFunc", 3, stencil_func),
    m("stencilFuncSeparate", 4, stencil_func_separate),
    m("stencilMask", 1, stencil_mask),
    m("stencilMaskSeparate", 2, stencil_mask_separate),
    m("stencilOp", 3, stencil_op),
    m("stencilOpSeparate", 4, stencil_op_separate),
    m("viewport", 4, viewport),
    m("flush", 0, flush),
    m("finish", 0, finish),
    // Queries
    m("getParameter", 1, get_parameter),
    ml("getError", 0, get_error),
    m("isEnabled", 1, is_enabled),
    m("getBufferParameter", 2, get_buffer_parameter),
    m("getRenderbufferParameter", 2, get_renderbuffer_parameter),
    m("getTexParameter", 2, get_tex_parameter),
    m("getVertexAttrib", 2, get_vertex_attrib),
    m("getVertexAttribOffset", 2, get_vertex_attrib_offset),
    m("getFramebufferAttachmentParameter", 3, get_framebuffer_attachment_parameter),
    ml("isContextLost", 0, is_context_lost),
    m("getContextAttributes", 0, get_context_attributes),
    ml("getSupportedExtensions", 0, get_supported_extensions),
    ml("getExtension", 1, get_extension),
    m("makeXRCompatible", 0, make_xr_compatible),
    // Buffers
    m("createBuffer", 0, create_buffer),
    m("deleteBuffer", 1, delete_buffer),
    m("isBuffer", 1, is_buffer),
    m("bindBuffer", 2, bind_buffer),
    m("bufferData", 3, buffer_data),
    m("bufferSubData", 3, buffer_sub_data),
    // Shaders and programs
    m("createShader", 1, create_shader),
    m("deleteShader", 1, delete_shader),
    m("isShader", 1, is_shader),
    m("shaderSource", 2, shader_source),
    m("getShaderSource", 1, get_shader_source),
    m("compileShader", 1, compile_shader),
    m("getShaderParameter", 2, get_shader_parameter),
    m("getShaderInfoLog", 1, get_shader_info_log),
    m("getShaderPrecisionFormat", 2, get_shader_precision_format),
    m("createProgram", 0, create_program),
    m("deleteProgram", 1, delete_program),
    m("isProgram", 1, is_program),
    m("attachShader", 2, attach_shader),
    m("detachShader", 2, detach_shader),
    m("linkProgram", 1, link_program),
    m("validateProgram", 1, validate_program),
    m("useProgram", 1, use_program),
    m("getProgramParameter", 2, get_program_parameter),
    m("getProgramInfoLog", 1, get_program_info_log),
    m("bindAttribLocation", 3, bind_attrib_location),
    m("getAttribLocation", 2, get_attrib_location),
    m("getUniformLocation", 2, get_uniform_location),
    m("getActiveUniform", 2, get_active_uniform),
    m("getActiveAttrib", 2, get_active_attrib),
    m("getUniform", 2, get_uniform),
    // Vertex attributes
    m("enableVertexAttribArray", 1, enable_vertex_attrib_array),
    m("disableVertexAttribArray", 1, disable_vertex_attrib_array),
    m("vertexAttribPointer", 6, vertex_attrib_pointer),
    m("vertexAttrib1f", 2, vertex_attrib_1f),
    m("vertexAttrib2f", 3, vertex_attrib_2f),
    m("vertexAttrib3f", 4, vertex_attrib_3f),
    m("vertexAttrib4f", 5, vertex_attrib_4f),
    m("vertexAttrib1fv", 2, vertex_attrib_fv),
    m("vertexAttrib2fv", 2, vertex_attrib_fv),
    m("vertexAttrib3fv", 2, vertex_attrib_fv),
    m("vertexAttrib4fv", 2, vertex_attrib_fv),
    // Uniforms
    m("uniform1f", 2, uniform_1f),
    m("uniform2f", 3, uniform_2f),
    m("uniform3f", 4, uniform_3f),
    m("uniform4f", 5, uniform_4f),
    m("uniform1i", 2, uniform_1i),
    m("uniform2i", 3, uniform_2i),
    m("uniform3i", 4, uniform_3i),
    m("uniform4i", 5, uniform_4i),
    m("uniform1fv", 2, uniform_1fv),
    m("uniform2fv", 2, uniform_2fv),
    m("uniform3fv", 2, uniform_3fv),
    m("uniform4fv", 2, uniform_4fv),
    m("uniform1iv", 2, uniform_1iv),
    m("uniform2iv", 2, uniform_2iv),
    m("uniform3iv", 2, uniform_3iv),
    m("uniform4iv", 2, uniform_4iv),
    m("uniformMatrix2fv", 3, uniform_matrix_2fv),
    m("uniformMatrix3fv", 3, uniform_matrix_3fv),
    m("uniformMatrix4fv", 3, uniform_matrix_4fv),
    // Textures
    m("createTexture", 0, create_texture),
    m("deleteTexture", 1, delete_texture),
    m("isTexture", 1, is_texture),
    m("bindTexture", 2, bind_texture),
    m("texImage2D", 6, tex_image_2d),
    m("texSubImage2D", 7, tex_sub_image_2d),
    m("texParameterf", 3, tex_parameterf),
    m("texParameteri", 3, tex_parameteri),
    m("generateMipmap", 1, generate_mipmap),
    m("compressedTexImage2D", 7, compressed_tex_image_2d),
    m("compressedTexSubImage2D", 8, compressed_tex_sub_image_2d),
    m("copyTexImage2D", 8, copy_tex_image_2d),
    m("copyTexSubImage2D", 8, copy_tex_sub_image_2d),
    // Framebuffers and renderbuffers
    m("createFramebuffer", 0, create_framebuffer),
    m("deleteFramebuffer", 1, delete_framebuffer),
    m("isFramebuffer", 1, is_framebuffer),
    m("bindFramebuffer", 2, bind_framebuffer),
    m("framebufferTexture2D", 5, framebuffer_texture_2d),
    m("framebufferRenderbuffer", 4, framebuffer_renderbuffer),
    m("checkFramebufferStatus", 1, check_framebuffer_status),
    m("createRenderbuffer", 0, create_renderbuffer),
    m("deleteRenderbuffer", 1, delete_renderbuffer),
    m("isRenderbuffer", 1, is_renderbuffer),
    m("bindRenderbuffer", 2, bind_renderbuffer),
    m("renderbufferStorage", 4, renderbuffer_storage),
    m("readPixels", 7, read_pixels),
    // Drawing
    m("clear", 1, clear),
    m("drawArrays", 3, draw_arrays),
    m("drawElements", 4, draw_elements),
    // --- WebGL 2 only ---
    m2("getIndexedParameter", 2, get_indexed_parameter),
    m2("getInternalformatParameter", 3, get_internalformat_parameter),
    m2("copyBufferSubData", 5, copy_buffer_sub_data),
    m2("getBufferSubData", 3, get_buffer_sub_data),
    m2("blitFramebuffer", 10, blit_framebuffer),
    m2("framebufferTextureLayer", 5, framebuffer_texture_layer),
    m2("invalidateFramebuffer", 2, invalidate_framebuffer),
    m2("readBuffer", 1, read_buffer),
    m2("renderbufferStorageMultisample", 5, renderbuffer_storage_multisample),
    m2("texStorage2D", 5, tex_storage_2d),
    m2("texStorage3D", 6, tex_storage_3d),
    m2("texImage3D", 10, tex_image_3d),
    m2("texSubImage3D", 11, tex_sub_image_3d),
    m2("copyTexSubImage3D", 9, copy_tex_sub_image_3d),
    m2("drawBuffers", 1, draw_buffers),
    m2("drawArraysInstanced", 4, draw_arrays_instanced),
    m2("drawElementsInstanced", 5, draw_elements_instanced),
    m2("drawRangeElements", 6, draw_range_elements),
    m2("vertexAttribDivisor", 2, vertex_attrib_divisor),
    m2("vertexAttribIPointer", 5, vertex_attrib_i_pointer),
    m2("vertexAttribI4i", 5, vertex_attrib_i4i),
    m2("vertexAttribI4ui", 5, vertex_attrib_i4ui),
    m2("vertexAttribI4iv", 2, vertex_attrib_i4iv),
    m2("vertexAttribI4uiv", 2, vertex_attrib_i4uiv),
    m2("clearBufferfv", 3, clear_buffer_fv),
    m2("clearBufferiv", 3, clear_buffer_iv),
    m2("clearBufferuiv", 3, clear_buffer_uiv),
    m2("clearBufferfi", 4, clear_buffer_fi),
    m2("uniform1ui", 2, uniform_1ui),
    m2("uniform2ui", 3, uniform_2ui),
    m2("uniform3ui", 4, uniform_3ui),
    m2("uniform4ui", 5, uniform_4ui),
    m2("uniform1uiv", 2, uniform_1uiv),
    m2("uniform2uiv", 2, uniform_2uiv),
    m2("uniform3uiv", 2, uniform_3uiv),
    m2("uniform4uiv", 2, uniform_4uiv),
    m2("uniformMatrix2x3fv", 3, uniform_matrix_2x3fv),
    m2("uniformMatrix2x4fv", 3, uniform_matrix_2x4fv),
    m2("uniformMatrix3x2fv", 3, uniform_matrix_3x2fv),
    m2("uniformMatrix3x4fv", 3, uniform_matrix_3x4fv),
    m2("uniformMatrix4x2fv", 3, uniform_matrix_4x2fv),
    m2("uniformMatrix4x3fv", 3, uniform_matrix_4x3fv),
    m2("getFragDataLocation", 2, get_frag_data_location),
    m2("getUniformBlockIndex", 2, get_uniform_block_index),
    m2("uniformBlockBinding", 3, uniform_block_binding),
    m2("getActiveUniformBlockName", 2, get_active_uniform_block_name),
    m2("getActiveUniformBlockParameter", 3, get_active_uniform_block_parameter),
    m2("getUniformIndices", 2, get_uniform_indices),
    m2("getActiveUniforms", 3, get_active_uniforms),
    m2("transformFeedbackVaryings", 3, transform_feedback_varyings),
    m2("getTransformFeedbackVarying", 2, get_transform_feedback_varying),
    m2("createVertexArray", 0, create_vertex_array),
    m2("deleteVertexArray", 1, delete_vertex_array),
    m2("isVertexArray", 1, is_vertex_array),
    m2("bindVertexArray", 1, bind_vertex_array),
    m2("bindBufferBase", 3, bind_buffer_base),
    m2("bindBufferRange", 5, bind_buffer_range),
    m2("createQuery", 0, create_query),
    m2("deleteQuery", 1, delete_query),
    m2("isQuery", 1, is_query),
    m2("beginQuery", 2, begin_query),
    m2("endQuery", 1, end_query),
    m2("getQuery", 2, get_query),
    m2("getQueryParameter", 2, get_query_parameter),
    m2("createSampler", 0, create_sampler),
    m2("deleteSampler", 1, delete_sampler),
    m2("isSampler", 1, is_sampler),
    m2("bindSampler", 2, bind_sampler),
    m2("samplerParameteri", 3, sampler_parameteri),
    m2("samplerParameterf", 3, sampler_parameterf),
    m2("getSamplerParameter", 2, get_sampler_parameter),
    m2("fenceSync", 2, fence_sync),
    m2("isSync", 1, is_sync),
    m2("deleteSync", 1, delete_sync),
    m2("clientWaitSync", 3, client_wait_sync),
    m2("waitSync", 3, wait_sync),
    m2("getSyncParameter", 2, get_sync_parameter),
    m2("createTransformFeedback", 0, create_transform_feedback),
    m2("deleteTransformFeedback", 1, delete_transform_feedback),
    m2("isTransformFeedback", 1, is_transform_feedback),
    m2("bindTransformFeedback", 2, bind_transform_feedback),
    m2("beginTransformFeedback", 1, begin_transform_feedback),
    m2("endTransformFeedback", 0, end_transform_feedback),
    m2("pauseTransformFeedback", 0, pause_transform_feedback),
    m2("resumeTransformFeedback", 0, resume_transform_feedback),
];

// --- Template installation ----------------------------------------------

/// Install the WebGL methods and attributes on the interface prototypes.
pub(super) fn install_template_bindings<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    name: &str,
) {
    // WebGLActiveInfo / WebGLShaderPrecisionFormat attribute getters.
    aries_webapi::webgl_values::install_value_template_bindings(scope, template, name);
    let webgl2 = match name {
        "WebGLRenderingContext" => false,
        "WebGL2RenderingContext" => true,
        _ => return,
    };
    let prototype = template.prototype_template(scope);
    for (index, method) in METHODS.iter().enumerate() {
        if method.webgl2_only && !webgl2 {
            continue;
        }
        let data = callback_data_index_value(scope, index);
        let function = v8::FunctionTemplate::builder(dispatch_method)
            .length(method.length)
            .data(data)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope);
        if let Some(key) = v8_string(scope, method.name) {
            function.set_class_name(key);
            prototype.set_with_attr(key.into(), function.into(), v8::PropertyAttribute::NONE);
        }
    }
    let width_getter = v8::FunctionTemplate::builder(drawing_buffer_width)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    prototype.set_accessor_property(
        v8str(scope, "drawingBufferWidth").into(),
        Some(width_getter),
        None,
        v8::PropertyAttribute::NONE,
    );
    let height_getter = v8::FunctionTemplate::builder(drawing_buffer_height)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    prototype.set_accessor_property(
        v8str(scope, "drawingBufferHeight").into(),
        Some(height_getter),
        None,
        v8::PropertyAttribute::NONE,
    );
    for (name, slot) in [("drawingBufferColorSpace", 0usize), ("unpackColorSpace", 1usize)] {
        let data = callback_data_index_value(scope, slot);
        let getter = v8::FunctionTemplate::builder(color_space_getter)
            .data(data)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope);
        let setter = v8::FunctionTemplate::builder(color_space_setter)
            .data(data)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope);
        prototype.set_accessor_property(
            v8str(scope, name).into(),
            Some(getter),
            Some(setter),
            v8::PropertyAttribute::NONE,
        );
    }
}

// --- Dispatch ---------------------------------------------------------------

fn dispatch_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some(index) = aries_v8_util::callback_data_index(scope, &args) else {
        return;
    };
    let Some(method) = METHODS.get(index) else {
        return;
    };
    run(scope, &args, &mut rv, args.this(), method.function, method.works_when_lost);
}

/// Entry point for functions on extension objects (`OES_vertex_array_object`
/// and friends). They carry an index into `extensions::all_ext_methods()`.
pub(super) fn dispatch_extension_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let Some(index) = aries_v8_util::callback_data_index(scope, &args) else {
        return;
    };
    let Some(method) = extensions::ext_method(index) else {
        return;
    };
    let Some(context) = extensions::context_object_of(scope, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    // Losing and restoring the context must work while it is lost.
    let works_when_lost = matches!(method.name, "loseContext" | "restoreContext");
    run(scope, &args, &mut rv, context, method.function, works_when_lost);
}

fn run<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
    context: v8::Local<'s, v8::Object>,
    function: MethodFn,
    works_when_lost: bool,
) {
    let Some(id) = get_private_value(scope, context, CTX_SLOT).and_then(|value| value.uint32_value(scope))
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    // An evicted context has no state any more: it behaves as a lost context.
    let Some(shared) = state::lookup(id) else {
        rv.set_null();
        return;
    };
    // Script re-entering WebGL from inside a call (through a valueOf, say)
    // finds the state borrowed; ignore that call rather than aliasing it.
    let Ok(mut guard) = shared.try_borrow_mut() else {
        return;
    };
    if guard.lost && !works_when_lost {
        rv.set_null();
        return;
    }
    guard.ctx.make_current();
    let returned = {
        let mut call = Call { scope: &mut *scope, args, st: &mut *guard, this: context };
        function(&mut call)
    };
    let notify = guard.ctx.is_dirty() && !guard.notified;
    if notify {
        guard.notified = true;
    }
    drop(guard);
    if notify {
        notify_canvas_changed(scope, context);
    }
    match returned {
        Ret::Undefined => rv.set_undefined(),
        Ret::Null => rv.set_null(),
        Ret::Bool(value) => rv.set_bool(value),
        Ret::Int(value) => rv.set_int32(value),
        Ret::Uint(value) => rv.set_uint32(value),
        Ret::Num(value) => rv.set_double(value),
        Ret::Str(text) => match v8::String::new(scope, &text) {
            Some(text) => rv.set(text.into()),
            None => rv.set_empty_string(),
        },
        Ret::Val(value) => rv.set(value),
    }
}

/// The page drew: ask the host to repaint the canvas.
fn notify_canvas_changed<'s>(scope: &mut v8::PinScope<'s, '_>, context: v8::Local<'s, v8::Object>) {
    let Some(canvas) = canvas_owner_from_context(scope, context) else {
        return;
    };
    if let Some((host, handle)) = html_canvas_identity(scope, canvas) {
        // SAFETY: the host pointer comes from the canvas wrapper's own
        // runtime and is used on its owner thread.
        unsafe { &mut *host }.mark_canvas_gpu_dirty(handle);
    }
}

// --- Accessors --------------------------------------------------------------

/// Run `f` on the state behind a context object.
fn with_state<'s, R>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    f: impl FnOnce(&mut WebGlState) -> R,
) -> Option<R> {
    let id = get_private_value(scope, context, CTX_SLOT)?.uint32_value(scope)?;
    let shared = state::lookup(id)?;
    let mut guard = shared.try_borrow_mut().ok()?;
    Some(f(&mut guard))
}

fn drawing_buffer_width<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let width = with_state(scope, args.this(), |state| state.ctx.size().width);
    rv.set_int32(width.unwrap_or(0) as i32);
}

fn drawing_buffer_height<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let height = with_state(scope, args.this(), |state| state.ctx.size().height);
    rv.set_int32(height.unwrap_or(0) as i32);
}

fn color_space_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    let slot = aries_v8_util::callback_data_index(scope, &args).unwrap_or(0);
    let value = with_state(scope, args.this(), |state| {
        if slot == 0 {
            state.drawing_buffer_color_space.clone()
        } else {
            state.unpack_color_space.clone()
        }
    })
    .unwrap_or_else(|| "srgb".to_owned());
    if let Some(value) = v8_string(scope, &value) {
        rv.set(value.into());
    }
}

fn color_space_setter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let slot = aries_v8_util::callback_data_index(scope, &args).unwrap_or(0);
    let Some(value) = args
        .get(0)
        .to_string(scope)
        .map(|value| value.to_rust_string_lossy(scope))
    else {
        return;
    };
    if !matches!(value.as_str(), "srgb" | "display-p3") {
        throw_type_error(
            scope,
            &format!("'{value}' is not a valid enum value of type PredefinedColorSpace."),
        );
        return;
    }
    let _ = with_state(scope, args.this(), |state| {
        if slot == 0 {
            state.drawing_buffer_color_space = value;
        } else {
            state.unpack_color_space = value;
        }
    });
}

// --- Context creation and canvas integration --------------------------------

fn attribute_bool<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    attributes: Option<v8::Local<'s, v8::Object>>,
    name: &str,
    default: bool,
) -> bool {
    let Some(attributes) = attributes else {
        return default;
    };
    let Some(key) = v8::String::new(scope, name) else {
        return default;
    };
    match attributes.get(scope, key.into()) {
        Some(value) if !value.is_undefined() => value.boolean_value(scope),
        _ => default,
    }
}

/// Create the GL context behind a freshly built WebGL context object and
/// connect it to `canvas`. Returns false when no GL is available; the caller
/// then makes `getContext` return null, as browsers do.
pub(crate) fn create_gl_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    context: v8::Local<'s, v8::Object>,
    canvas: v8::Local<'s, v8::Object>,
    webgl2: bool,
    attributes: v8::Local<'s, v8::Value>,
) -> bool {
    let (width, height) = canvas_like_dimensions(scope, canvas).unwrap_or((300, 150));
    let dictionary = v8::Local::<v8::Object>::try_from(attributes).ok();
    let defaults = ContextAttributes::default();
    let attributes = ContextAttributes {
        alpha: attribute_bool(scope, dictionary, "alpha", defaults.alpha),
        depth: attribute_bool(scope, dictionary, "depth", defaults.depth),
        stencil: attribute_bool(scope, dictionary, "stencil", defaults.stencil),
        antialias: attribute_bool(scope, dictionary, "antialias", defaults.antialias),
        premultiplied_alpha: attribute_bool(
            scope,
            dictionary,
            "premultipliedAlpha",
            defaults.premultiplied_alpha,
        ),
        preserve_drawing_buffer: attribute_bool(
            scope,
            dictionary,
            "preserveDrawingBuffer",
            defaults.preserve_drawing_buffer,
        ),
    };
    let gl = match GlContext::new(attributes, webgl2, width, height) {
        Ok(gl) => gl,
        Err(error) => {
            tracing::warn!(target: "aries_webgl", %error, "WebGL context creation failed");
            return false;
        }
    };
    let (id, shared) = state::register(|id| WebGlState::new(gl, id, webgl2));
    let id_value = v8::Number::new(scope, f64::from(id));
    set_private_value(scope, context, CTX_SLOT, id_value.into());
    set_private_value(scope, canvas, CANVAS_GL_SLOT, id_value.into());
    if let Some((host, handle)) = html_canvas_identity(scope, canvas) {
        let shared_for_layer = shared.clone();
        // The host pulls a frame from this closure whenever it paints.
        let source: GpuFrameSource = Rc::new(move || {
            let mut state = shared.try_borrow_mut().ok()?;
            let (width, height, rgba) = state.take_new_frame()?;
            Some(GpuFrame { width, height, rgba })
        });
        // SAFETY: the host pointer comes from the canvas wrapper's own
        // runtime and is used on its owner thread.
        unsafe { &mut *host }.set_canvas_gpu_source(handle, source);
        // Zero-copy path: the window draws the canvas from a GPU copy. Falls
        // back to the pixel source above when layers are off or unavailable.
        let layer_state = shared_for_layer;
        let presenter: aries_gpu_layer::LayerPresenter = Rc::new(move |slot| {
            use aries_gpu_layer::LayerPresent;
            let Ok(mut state) = layer_state.try_borrow_mut() else {
                return LayerPresent::Busy;
            };
            if state.lost {
                return LayerPresent::Unavailable;
            }
            state.ctx.make_current();
            let result = state.ctx.present_to_slot(slot);
            if result != LayerPresent::Unavailable {
                state.notified = false;
            }
            result
        });
        if aries_gpu_layer::interop_enabled() {
            unsafe { &mut *host }.set_canvas_gpu_layer(handle, attributes.alpha, presenter);
        }
    }
    true
}

/// The canvas `width`/`height` changed: resize the drawing buffer to match.
pub(in crate::context_bootstrap) fn resize_for_canvas<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    canvas: v8::Local<'s, v8::Object>,
) {
    let Some(id) = get_private_value(scope, canvas, CANVAS_GL_SLOT).and_then(|value| value.uint32_value(scope))
    else {
        return;
    };
    let Some((width, height)) = canvas_like_dimensions(scope, canvas) else {
        return;
    };
    let Some(shared) = state::lookup(id) else {
        return;
    };
    if let Ok(mut state) = shared.try_borrow_mut() {
        if let Err(error) = state.ctx.resize(width, height) {
            tracing::warn!(target: "aries_webgl", %error, "WebGL drawing buffer resize failed");
            state.lost = true;
        }
        state.backing_stale = false;
    }
}

/// Copy the newest WebGL frame into the canvas pixel store so readers of that
/// store (`toDataURL`, `toBlob`, `drawImage`, `createImageBitmap`) see it.
pub(in crate::context_bootstrap) fn sync_canvas_backing_store<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    canvas: v8::Local<'s, v8::Object>,
) {
    let Some(id) = get_private_value(scope, canvas, CANVAS_GL_SLOT).and_then(|value| value.uint32_value(scope))
    else {
        return;
    };
    let Some(shared) = state::lookup(id) else {
        return;
    };
    let frame = {
        let Ok(mut state) = shared.try_borrow_mut() else {
            return;
        };
        let fresh = state.take_new_frame().map(|(_, _, rgba)| rgba);
        let frame = fresh.or_else(|| if state.backing_stale { state.ctx.read_last_frame() } else { None });
        state.backing_stale = false;
        frame
    };
    if let Some(frame) = frame {
        with_canvas_like_pixels_mut(scope, canvas, true, |bytes, _width, _height| {
            if bytes.len() == frame.len() {
                bytes.copy_from_slice(&frame);
            }
        });
    }
}
