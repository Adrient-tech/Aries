//! Creating, deleting, binding and testing WebGL objects, plus queries,
//! samplers and sync objects.

use super::call::{Call, Ret, gl};
use super::state::Kind;

macro_rules! create {
    ($name:ident, $generate:ident, $kind:expr) => {
        pub(super) fn $name<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
            let mut name = 0u32;
            gl!(c, $generate(1, &mut name));
            if name == 0 {
                return Ret::Null;
            }
            Ret::Val(c.new_handle($kind, name).into())
        }
    };
}

macro_rules! delete {
    ($name:ident, $delete:ident, $kind:expr) => {
        pub(super) fn $name<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
            let Some(name) = c.handle(0, $kind) else {
                return Ret::Undefined;
            };
            if name != 0 {
                gl!(c, $delete(1, &name));
                c.forget($kind, name);
            }
            Ret::Undefined
        }
    };
}

macro_rules! is_object {
    ($name:ident, $test:ident, $kind:expr) => {
        pub(super) fn $name<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
            match c.handle(0, $kind) {
                Some(name) if name != 0 => Ret::Bool(gl!(c, $test(name)) != 0),
                _ => Ret::Bool(false),
            }
        }
    };
}

/// `bindX(target, object)`.
macro_rules! bind_target {
    ($name:ident, $bind:ident, $kind:expr) => {
        pub(super) fn $name<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
            let target = c.u32(0);
            if let Some(name) = c.handle(1, $kind) {
                gl!(c, $bind(target, name));
            }
            Ret::Undefined
        }
    };
}

create!(create_buffer, GenBuffers, Kind::Buffer);
create!(create_renderbuffer, GenRenderbuffers, Kind::Renderbuffer);
create!(create_texture, GenTextures, Kind::Texture);
create!(create_vertex_array, GenVertexArrays, Kind::VertexArray);
create!(create_query, GenQueries, Kind::Query);
create!(create_sampler, GenSamplers, Kind::Sampler);
create!(create_transform_feedback, GenTransformFeedbacks, Kind::TransformFeedback);

/// Framebuffers are created through `GenFramebuffers` but bound/deleted with
/// special handling of the canvas drawing buffer, so they get their own fn.
pub(super) fn create_framebuffer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let mut name = 0u32;
    gl!(c, GenFramebuffers(1, &mut name));
    if name == 0 {
        return Ret::Null;
    }
    Ret::Val(c.new_handle(Kind::Framebuffer, name).into())
}

delete!(delete_buffer, DeleteBuffers, Kind::Buffer);
delete!(delete_renderbuffer, DeleteRenderbuffers, Kind::Renderbuffer);
delete!(delete_texture, DeleteTextures, Kind::Texture);
delete!(delete_vertex_array, DeleteVertexArrays, Kind::VertexArray);
delete!(delete_query, DeleteQueries, Kind::Query);
delete!(delete_sampler, DeleteSamplers, Kind::Sampler);
delete!(delete_transform_feedback, DeleteTransformFeedbacks, Kind::TransformFeedback);

pub(super) fn delete_framebuffer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(name) = c.handle(0, Kind::Framebuffer) else {
        return Ret::Undefined;
    };
    if name == 0 {
        return Ret::Undefined;
    }
    gl!(c, DeleteFramebuffers(1, &name));
    c.forget(Kind::Framebuffer, name);
    // Deleting a bound framebuffer binds GL's own framebuffer 0; the page
    // expects its canvas instead.
    let default = c.st.ctx.default_framebuffer();
    if c.st.draw_fb == name {
        c.st.draw_fb = 0;
        gl!(c, BindFramebuffer(0x8CA9, default));
    }
    if c.st.read_fb == name {
        c.st.read_fb = 0;
        gl!(c, BindFramebuffer(0x8CA8, default));
    }
    Ret::Undefined
}

is_object!(is_buffer, IsBuffer, Kind::Buffer);
is_object!(is_framebuffer, IsFramebuffer, Kind::Framebuffer);
is_object!(is_renderbuffer, IsRenderbuffer, Kind::Renderbuffer);
is_object!(is_texture, IsTexture, Kind::Texture);
is_object!(is_program, IsProgram, Kind::Program);
is_object!(is_shader, IsShader, Kind::Shader);
is_object!(is_vertex_array, IsVertexArray, Kind::VertexArray);
is_object!(is_query, IsQuery, Kind::Query);
is_object!(is_sampler, IsSampler, Kind::Sampler);
is_object!(is_transform_feedback, IsTransformFeedback, Kind::TransformFeedback);

bind_target!(bind_buffer, BindBuffer, Kind::Buffer);
bind_target!(bind_renderbuffer, BindRenderbuffer, Kind::Renderbuffer);
bind_target!(bind_texture, BindTexture, Kind::Texture);
bind_target!(bind_transform_feedback, BindTransformFeedback, Kind::TransformFeedback);

pub(super) fn bind_vertex_array<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let Some(name) = c.handle(0, Kind::VertexArray) {
        gl!(c, BindVertexArray(name));
    }
    Ret::Undefined
}

pub(super) fn bind_sampler<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let unit = c.u32(0);
    if let Some(name) = c.handle(1, Kind::Sampler) {
        gl!(c, BindSampler(unit, name));
    }
    Ret::Undefined
}

pub(super) fn bind_buffer_base<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, index) = (c.u32(0), c.u32(1));
    if let Some(name) = c.handle(2, Kind::Buffer) {
        gl!(c, BindBufferBase(target, index, name));
    }
    Ret::Undefined
}

pub(super) fn bind_buffer_range<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, index) = (c.u32(0), c.u32(1));
    let (offset, size) = (c.f64(3) as isize, c.f64(4) as isize);
    if let Some(name) = c.handle(2, Kind::Buffer) {
        gl!(c, BindBufferRange(target, index, name, offset, size));
    }
    Ret::Undefined
}

// --- Queries ------------------------------------------------------------

pub(super) fn get_query<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, pname) = (c.u32(0), c.u32(1));
    let mut value = 0i32;
    gl!(c, GetQueryiv(target, pname, &mut value));
    // CURRENT_QUERY returns the WebGLQuery object (or null).
    if pname == 0x8865 {
        return c.find_handle(Kind::Query, value as u32);
    }
    Ret::Int(value)
}

pub(super) fn get_query_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(query) = c.handle(0, Kind::Query) else {
        return Ret::Null;
    };
    let pname = c.u32(1);
    let mut value = 0u32;
    gl!(c, GetQueryObjectuiv(query, pname, &mut value));
    if pname == 0x8867 {
        Ret::Bool(value != 0)
    } else {
        Ret::Uint(value)
    }
}

// --- Samplers --------------------------------------------------------------

pub(super) fn get_sampler_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(sampler) = c.handle(0, Kind::Sampler) else {
        return Ret::Null;
    };
    let pname = c.u32(1);
    // Min/max LOD and anisotropy are floats; everything else is an enum or int.
    if matches!(pname, 0x813A | 0x813B | 0x84FE) {
        let mut value = 0f32;
        gl!(c, GetSamplerParameterfv(sampler, pname, &mut value));
        return Ret::Num(f64::from(value));
    }
    let mut value = 0i32;
    gl!(c, GetSamplerParameteriv(sampler, pname, &mut value));
    Ret::Int(value)
}

// --- Sync objects ----------------------------------------------------------

pub(super) fn fence_sync<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (condition, flags) = (c.u32(0), c.u32(1));
    let sync = gl!(c, FenceSync(condition, flags));
    if sync.is_null() {
        c.gl_error_invalid_enum();
        return Ret::Null;
    }
    let id = c.st.next_sync;
    c.st.next_sync = c.st.next_sync.wrapping_add(1).max(1);
    c.st.syncs.insert(id, sync as usize);
    Ret::Val(c.new_handle(Kind::Sync, id).into())
}

fn sync_pointer(c: &mut Call<'_, '_, '_>) -> Option<*const std::ffi::c_void> {
    let id = c.handle(0, Kind::Sync)?;
    c.st.syncs.get(&id).map(|pointer| *pointer as *const std::ffi::c_void)
}

pub(super) fn delete_sync<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let Some(id) = c.handle(0, Kind::Sync)
        && let Some(pointer) = c.st.syncs.remove(&id)
    {
        gl!(c, DeleteSync(pointer as *const std::ffi::c_void));
    }
    Ret::Undefined
}

pub(super) fn is_sync<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    match sync_pointer(c) {
        Some(pointer) => Ret::Bool(gl!(c, IsSync(pointer)) != 0),
        None => Ret::Bool(false),
    }
}

pub(super) fn client_wait_sync<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(pointer) = sync_pointer(c) else {
        return Ret::Uint(0x911D);
    };
    let flags = c.u32(1);
    let timeout = c.f64(2);
    let timeout = if timeout.is_finite() && timeout >= 0.0 { timeout as u64 } else { u64::MAX };
    Ret::Uint(gl!(c, ClientWaitSync(pointer, flags, timeout)))
}

/// `waitSync` is a server-side wait; with one queue a flush is equivalent.
pub(super) fn wait_sync<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    gl!(c, Flush());
    Ret::Undefined
}

pub(super) fn get_sync_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(pointer) = sync_pointer(c) else {
        return Ret::Null;
    };
    let pname = c.u32(1);
    let mut value = 0i32;
    let mut length = 0i32;
    gl!(c, GetSynciv(pointer, pname, 1, &mut length, &mut value));
    Ret::Uint(value as u32)
}

// --- Context-level queries --------------------------------------------------

pub(super) fn is_context_lost<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    Ret::Bool(c.st.lost)
}

fn boolean<'s>(c: &mut Call<'_, 's, '_>, value: bool) -> v8::Local<'s, v8::Value> {
    v8::Boolean::new(c.scope, value).into()
}

pub(super) fn get_context_attributes<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let attributes = c.st.ctx.attributes;
    let multisampled = attributes.antialias && c.st.ctx.is_multisampled();
    let alpha = boolean(c, attributes.alpha);
    let antialias = boolean(c, multisampled);
    let depth = boolean(c, attributes.depth);
    let stencil = boolean(c, attributes.stencil);
    let premultiplied = boolean(c, attributes.premultiplied_alpha);
    let preserve = boolean(c, attributes.preserve_drawing_buffer);
    let no = boolean(c, false);
    let power = c.new_string("default");
    let object = v8::Object::new(c.scope);
    for (name, value) in [
        ("alpha", alpha),
        ("antialias", antialias),
        ("depth", depth),
        ("desynchronized", no),
        ("failIfMajorPerformanceCaveat", no),
        ("powerPreference", power),
        ("premultipliedAlpha", premultiplied),
        ("preserveDrawingBuffer", preserve),
        ("stencil", stencil),
        ("xrCompatible", no),
    ] {
        if let Some(key) = v8::String::new(c.scope, name) {
            let _ = object.create_data_property(c.scope, key.into(), value);
        }
    }
    Ret::Val(object.into())
}

/// `makeXRCompatible()` resolves immediately; there is no XR device.
pub(super) fn make_xr_compatible<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(resolver) = v8::PromiseResolver::new(c.scope) else {
        return Ret::Undefined;
    };
    let undefined = v8::undefined(c.scope);
    let _ = resolver.resolve(c.scope, undefined.into());
    Ret::Val(resolver.get_promise(c.scope).into())
}
