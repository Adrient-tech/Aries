//! WebGL extension objects. Most WebGL 1 extensions are core features of the
//! OpenGL ES 3 context Aries runs on, so they only need the legacy names and
//! constants; the rest are offered only when the driver advertises them.

use super::call::{Call, Ret};
use super::methods_gl::{draw_arrays_instanced, draw_elements_instanced, vertex_attrib_divisor};
use super::methods_obj::{bind_vertex_array, create_vertex_array, delete_vertex_array, is_vertex_array};
use super::methods_tex::draw_buffers;
use super::state::{CTX_SLOT, WebGlState};
use super::{MethodFn, dispatch_extension_call};
use crate::util::{get_private_object, set_private_value};

/// Private slot on an extension object pointing back at its context object.
pub(super) const CONTEXT_OBJECT_SLOT: &str = "__ariesGlContextObject";

pub(super) struct ExtMethod {
    pub(super) name: &'static str,
    pub(super) length: i32,
    pub(super) function: MethodFn,
}

const ANGLE_METHODS: &[ExtMethod] = &[
    ExtMethod { name: "drawArraysInstancedANGLE", length: 4, function: draw_arrays_instanced },
    ExtMethod { name: "drawElementsInstancedANGLE", length: 5, function: draw_elements_instanced },
    ExtMethod { name: "vertexAttribDivisorANGLE", length: 2, function: vertex_attrib_divisor },
];

const VAO_METHODS: &[ExtMethod] = &[
    ExtMethod { name: "createVertexArrayOES", length: 0, function: create_vertex_array },
    ExtMethod { name: "deleteVertexArrayOES", length: 1, function: delete_vertex_array },
    ExtMethod { name: "isVertexArrayOES", length: 1, function: is_vertex_array },
    ExtMethod { name: "bindVertexArrayOES", length: 1, function: bind_vertex_array },
];

const DRAW_BUFFERS_METHODS: &[ExtMethod] =
    &[ExtMethod { name: "drawBuffersWEBGL", length: 1, function: draw_buffers }];

const LOSE_CONTEXT_METHODS: &[ExtMethod] = &[
    ExtMethod { name: "loseContext", length: 0, function: lose_context },
    ExtMethod { name: "restoreContext", length: 0, function: restore_context },
];

/// Every extension method, flat, so the dispatcher can address one by index.
pub(super) fn all_ext_methods() -> impl Iterator<Item = &'static ExtMethod> {
    [ANGLE_METHODS, VAO_METHODS, DRAW_BUFFERS_METHODS, LOSE_CONTEXT_METHODS]
        .into_iter()
        .flatten()
}

pub(super) fn ext_method(index: usize) -> Option<&'static ExtMethod> {
    all_ext_methods().nth(index)
}

fn methods_for(name: &str) -> &'static [ExtMethod] {
    match name {
        "ANGLE_instanced_arrays" => ANGLE_METHODS,
        "OES_vertex_array_object" => VAO_METHODS,
        "WEBGL_draw_buffers" => DRAW_BUFFERS_METHODS,
        "WEBGL_lose_context" => LOSE_CONTEXT_METHODS,
        _ => &[],
    }
}

/// Index of `methods_for(name)[0]` inside `all_ext_methods()`.
fn method_base(name: &str) -> usize {
    match name {
        "ANGLE_instanced_arrays" => 0,
        "OES_vertex_array_object" => ANGLE_METHODS.len(),
        "WEBGL_draw_buffers" => ANGLE_METHODS.len() + VAO_METHODS.len(),
        "WEBGL_lose_context" => ANGLE_METHODS.len() + VAO_METHODS.len() + DRAW_BUFFERS_METHODS.len(),
        _ => 0,
    }
}

fn constants_for(name: &str) -> Vec<(String, u32)> {
    let fixed = |items: &[(&str, u32)]| -> Vec<(String, u32)> {
        items.iter().map(|(name, value)| ((*name).to_owned(), *value)).collect()
    };
    match name {
        "ANGLE_instanced_arrays" => fixed(&[("VERTEX_ATTRIB_ARRAY_DIVISOR_ANGLE", 0x88FE)]),
        "OES_vertex_array_object" => fixed(&[("VERTEX_ARRAY_BINDING_OES", 0x85B5)]),
        "WEBGL_draw_buffers" => {
            let mut items = fixed(&[
                ("MAX_COLOR_ATTACHMENTS_WEBGL", 0x8CDF),
                ("MAX_DRAW_BUFFERS_WEBGL", 0x8824),
            ]);
            for index in 0..16u32 {
                items.push((format!("COLOR_ATTACHMENT{index}_WEBGL"), 0x8CE0 + index));
                items.push((format!("DRAW_BUFFER{index}_WEBGL"), 0x8825 + index));
            }
            items
        }
        "OES_standard_derivatives" => fixed(&[("FRAGMENT_SHADER_DERIVATIVE_HINT_OES", 0x8B8B)]),
        "OES_texture_half_float" => fixed(&[("HALF_FLOAT_OES", 0x8D61)]),
        "EXT_blend_minmax" => fixed(&[("MIN_EXT", 0x8007), ("MAX_EXT", 0x8008)]),
        "WEBGL_depth_texture" => fixed(&[("UNSIGNED_INT_24_8_WEBGL", 0x84FA)]),
        "EXT_texture_filter_anisotropic" => fixed(&[
            ("TEXTURE_MAX_ANISOTROPY_EXT", 0x84FE),
            ("MAX_TEXTURE_MAX_ANISOTROPY_EXT", 0x84FF),
        ]),
        "WEBGL_debug_renderer_info" => {
            fixed(&[("UNMASKED_VENDOR_WEBGL", 0x9245), ("UNMASKED_RENDERER_WEBGL", 0x9246)])
        }
        "WEBGL_color_buffer_float" => fixed(&[
            ("RGBA32F_EXT", 0x8814),
            ("FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT", 0x8211),
            ("UNSIGNED_NORMALIZED_EXT", 0x8C17),
        ]),
        "EXT_color_buffer_half_float" => fixed(&[
            ("RGBA16F_EXT", 0x881A),
            ("RGB16F_EXT", 0x881B),
            ("FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT", 0x8211),
            ("UNSIGNED_NORMALIZED_EXT", 0x8C17),
        ]),
        "WEBGL_compressed_texture_s3tc" => fixed(&[
            ("COMPRESSED_RGB_S3TC_DXT1_EXT", 0x83F0),
            ("COMPRESSED_RGBA_S3TC_DXT1_EXT", 0x83F1),
            ("COMPRESSED_RGBA_S3TC_DXT3_EXT", 0x83F2),
            ("COMPRESSED_RGBA_S3TC_DXT5_EXT", 0x83F3),
        ]),
        _ => Vec::new(),
    }
}

const ALL_EXTENSIONS: &[&str] = &[
    "ANGLE_instanced_arrays",
    "EXT_blend_minmax",
    "EXT_color_buffer_float",
    "EXT_color_buffer_half_float",
    "EXT_float_blend",
    "EXT_frag_depth",
    "EXT_shader_texture_lod",
    "EXT_texture_filter_anisotropic",
    "OES_element_index_uint",
    "OES_fbo_render_mipmap",
    "OES_standard_derivatives",
    "OES_texture_float",
    "OES_texture_float_linear",
    "OES_texture_half_float",
    "OES_texture_half_float_linear",
    "OES_vertex_array_object",
    "WEBGL_color_buffer_float",
    "WEBGL_compressed_texture_s3tc",
    "WEBGL_debug_renderer_info",
    "WEBGL_depth_texture",
    "WEBGL_draw_buffers",
    "WEBGL_lose_context",
];

fn is_supported(state: &WebGlState, name: &str) -> bool {
    let has = |extension: &str| state.has_gl_extension(extension);
    let webgl1 = !state.webgl2;
    match name {
        "WEBGL_lose_context" | "WEBGL_debug_renderer_info" => true,
        // Core features of the GLES 3 context, exposed under their WebGL 1 names.
        "ANGLE_instanced_arrays"
        | "OES_vertex_array_object"
        | "WEBGL_draw_buffers"
        | "OES_standard_derivatives"
        | "OES_element_index_uint"
        | "EXT_frag_depth"
        | "EXT_shader_texture_lod"
        | "OES_texture_float"
        | "OES_texture_half_float"
        | "OES_texture_half_float_linear"
        | "EXT_blend_minmax"
        | "WEBGL_depth_texture"
        | "OES_fbo_render_mipmap" => webgl1,
        "EXT_color_buffer_half_float" => {
            has("GL_EXT_color_buffer_half_float") || has("GL_EXT_color_buffer_float")
        }
        "WEBGL_color_buffer_float" => webgl1 && has("GL_EXT_color_buffer_float"),
        "EXT_color_buffer_float" => state.webgl2 && has("GL_EXT_color_buffer_float"),
        "OES_texture_float_linear" => has("GL_OES_texture_float_linear"),
        "EXT_float_blend" => has("GL_EXT_float_blend"),
        "EXT_texture_filter_anisotropic" => has("GL_EXT_texture_filter_anisotropic"),
        "WEBGL_compressed_texture_s3tc" => has("GL_EXT_texture_compression_s3tc"),
        _ => false,
    }
}

pub(super) fn get_supported_extensions<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let names: Vec<&str> = ALL_EXTENSIONS
        .iter()
        .copied()
        .filter(|name| is_supported(c.st, name))
        .collect();
    let items: Vec<v8::Local<'s, v8::Value>> = names.iter().map(|name| c.new_string(name)).collect();
    Ret::Val(v8::Array::new_with_elements(c.scope, &items).into())
}

pub(super) fn get_extension<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let name = c.string(0);
    let Some(canonical) = ALL_EXTENSIONS.iter().copied().find(|candidate| candidate.eq_ignore_ascii_case(&name))
    else {
        return Ret::Null;
    };
    if !is_supported(c.st, canonical) {
        return Ret::Null;
    }
    // The same object is returned on every call.
    let slot = format!("__ariesGlExt:{canonical}");
    if let Some(existing) = get_private_object(c.scope, c.this, &slot) {
        return Ret::Val(existing.into());
    }
    let object = v8::Object::new(c.scope);
    let id = v8::Number::new(c.scope, f64::from(c.st.id));
    set_private_value(c.scope, object, CTX_SLOT, id.into());
    set_private_value(c.scope, object, CONTEXT_OBJECT_SLOT, c.this.into());
    for (constant, value) in constants_for(canonical) {
        if let Some(key) = v8::String::new(c.scope, &constant) {
            let value = v8::Number::new(c.scope, f64::from(value));
            let _ = object.define_own_property(
                c.scope,
                key.into(),
                value.into(),
                v8::PropertyAttribute::READ_ONLY | v8::PropertyAttribute::DONT_DELETE,
            );
        }
    }
    let base = method_base(canonical);
    for (offset, method) in methods_for(canonical).iter().enumerate() {
        let data = v8::Integer::new(c.scope, (base + offset) as i32);
        let Some(function) = v8::Function::builder(dispatch_extension_call)
            .data(data.into())
            .length(method.length)
            .build(c.scope)
        else {
            continue;
        };
        if let Some(key) = v8::String::new(c.scope, method.name) {
            let _ = object.define_own_property(
                c.scope,
                key.into(),
                function.into(),
                v8::PropertyAttribute::DONT_ENUM,
            );
        }
    }
    set_private_value(c.scope, c.this, &slot, object.into());
    Ret::Val(object.into())
}

// --- WEBGL_lose_context -----------------------------------------------------

/// Fire `webglcontextlost` / `webglcontextrestored` at the canvas.
fn dispatch_context_event(c: &mut Call<'_, '_, '_>, name: &str) {
    let Some(canvas) = super::super::backing_store::canvas_owner_from_context(c.scope, c.this) else {
        return;
    };
    let Some(constructor) = crate::util::global_constructor_object(c.scope, "WebGLContextEvent") else {
        return;
    };
    let Ok(constructor) = v8::Local::<v8::Function>::try_from(constructor) else {
        return;
    };
    let Some(type_name) = v8::String::new(c.scope, name) else {
        return;
    };
    let init = v8::Object::new(c.scope);
    if let Some(key) = v8::String::new(c.scope, "cancelable") {
        let yes = v8::Boolean::new(c.scope, true);
        let _ = init.create_data_property(c.scope, key.into(), yes.into());
    }
    let Some(event) = constructor.new_instance(c.scope, &[type_name.into(), init.into()]) else {
        return;
    };
    let _ = crate::util::call_object_method(c.scope, canvas, "dispatchEvent", &[event.into()]);
}

fn lose_context<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if !c.st.lost {
        c.st.lost = true;
        dispatch_context_event(c, "webglcontextlost");
    }
    Ret::Undefined
}

fn restore_context<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if c.st.lost {
        c.st.lost = false;
        c.st.error = 0;
        dispatch_context_event(c, "webglcontextrestored");
    }
    Ret::Undefined
}

/// Resolve the context object an extension object belongs to.
pub(super) fn context_object_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    extension: v8::Local<'s, v8::Object>,
) -> Option<v8::Local<'s, v8::Object>> {
    get_private_object(scope, extension, CONTEXT_OBJECT_SLOT)
}
