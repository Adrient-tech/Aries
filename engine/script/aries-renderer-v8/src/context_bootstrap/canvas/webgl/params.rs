//! `getParameter` and the other state queries.

use super::call::{Call, Ret, gl};
use super::state::Kind;

/// How `getParameter` reads and returns one parameter.
#[derive(Clone, Copy)]
enum P {
    Bool,
    Bool4,
    Int,
    Int2,
    Int4,
    Float,
    Float2,
    Float4,
    Int64,
    Handle(Kind),
}

const VENDOR: u32 = 0x1F00;
const RENDERER: u32 = 0x1F01;
const VERSION: u32 = 0x1F02;
const SHADING_LANGUAGE_VERSION: u32 = 0x8B8C;
const UNMASKED_VENDOR: u32 = 0x9245;
const UNMASKED_RENDERER: u32 = 0x9246;

fn classify(pname: u32) -> Option<P> {
    Some(match pname {
        0x0BE2 | 0x0B44 | 0x0B71 | 0x0B72 | 0x0BD0 | 0x8037 | 0x809E | 0x80A0 | 0x80AB
        | 0x0C11 | 0x0B90 | 0x8C89 | 0x8E24 | 0x8E23 => P::Bool,
        0x0C23 => P::Bool4,
        // Integer and enum state.
        0x84E0 | 0x0D55 | 0x80C8 | 0x80CA | 0x8009 | 0x883D | 0x80C9 | 0x80CB | 0x0D54
        | 0x0B45 | 0x0B74 | 0x0D56 | 0x0B46 | 0x8192 | 0x0D53 | 0x8B9A | 0x8B9B | 0x8869
        | 0x8DFB | 0x8DFC | 0x8B4D | 0x8B4C | 0x8872 | 0x8DFD | 0x0D33 | 0x851C | 0x84E8
        | 0x0D05 | 0x0D52 | 0x80A8 | 0x80A9 | 0x0B92 | 0x0B94 | 0x0B95 | 0x0B96 | 0x0B97
        | 0x0B93 | 0x0B98 | 0x8800 | 0x8801 | 0x8802 | 0x8803 | 0x8CA3 | 0x8CA4 | 0x8CA5
        | 0x0B91 | 0x0D57 | 0x0D50 | 0x0CF5 | 0x8073 | 0x80E8 | 0x80E9 | 0x8824 | 0x8B49
        | 0x8B4A | 0x88FF | 0x8905 | 0x8904 | 0x8B4B | 0x8C80 | 0x8C8A | 0x8C8B | 0x8CDF
        | 0x8D57 | 0x8A2B | 0x8A2D | 0x8A2E | 0x8A2F | 0x8A30 | 0x8A31 | 0x8A33 | 0x8A34
        | 0x9122 | 0x9125 | 0x0C02 | 0x0CF2 | 0x0CF3 | 0x0CF4 | 0x0D02 | 0x0D03 | 0x0D04
        | 0x806D | 0x806E | 0x8B8B | 0x8825..=0x8834 | 0x8C7F | 0x8C83 => P::Int,
        0x0B73 | 0x0B21 | 0x2A00 | 0x8038 | 0x80AA | 0x84FD | 0x84FF => P::Float,
        0x846D | 0x846E | 0x0B70 => P::Float2,
        0x8005 | 0x0C22 => P::Float4,
        0x0D3A => P::Int2,
        0x0C10 | 0x0BA2 => P::Int4,
        0x9111 | 0x8D6B | 0x9247 => P::Int64,
        0x8894 | 0x8895 | 0x88ED | 0x88EF | 0x8A28 | 0x8C8F | 0x8F36 | 0x8F37 => {
            P::Handle(Kind::Buffer)
        }
        0x8B8D => P::Handle(Kind::Program),
        0x8CA6 | 0x8CAA => P::Handle(Kind::Framebuffer),
        0x8CA7 => P::Handle(Kind::Renderbuffer),
        0x8069 | 0x8514 | 0x806A | 0x8C1D => P::Handle(Kind::Texture),
        0x85B5 => P::Handle(Kind::VertexArray),
        0x8919 => P::Handle(Kind::Sampler),
        0x8E25 => P::Handle(Kind::TransformFeedback),
        _ => return None,
    })
}

pub(super) fn get_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let pname = c.u32(0);
    let webgl2 = c.st.webgl2;
    // Values owned by the binding rather than by GL.
    match pname {
        0x9240 => return Ret::Bool(c.st.unpack_flip_y),
        0x9241 => return Ret::Bool(c.st.unpack_premultiply),
        0x9243 => return Ret::Int(0x9244),
        0x9242 => return Ret::Bool(c.st.lost),
        VENDOR => return Ret::Str("WebKit".to_owned()),
        RENDERER => return Ret::Str("WebKit WebGL".to_owned()),
        VERSION => {
            return Ret::Str(if webgl2 {
                "WebGL 2.0 (OpenGL ES 3.0 Aries)".to_owned()
            } else {
                "WebGL 1.0 (OpenGL ES 2.0 Aries)".to_owned()
            });
        }
        SHADING_LANGUAGE_VERSION => {
            return Ret::Str(if webgl2 {
                "WebGL GLSL ES 3.00 (OpenGL ES GLSL ES 3.0 Aries)".to_owned()
            } else {
                "WebGL GLSL ES 1.0 (OpenGL ES GLSL ES 1.0 Aries)".to_owned()
            });
        }
        UNMASKED_VENDOR => return Ret::Str(c.st.ctx.vendor.clone()),
        UNMASKED_RENDERER => return Ret::Str(c.st.ctx.renderer.clone()),
        0x86A3 => {
            let formats: &[u32] = if c.st.has_gl_extension("GL_EXT_texture_compression_s3tc") {
                &[0x83F0, 0x83F1, 0x83F2, 0x83F3]
            } else {
                &[]
            };
            return c.u32_array(formats);
        }
        // The page sees the canvas as its framebuffer.
        0x8CA6 => {
            let name = c.st.draw_fb;
            return handle_or_null(c, Kind::Framebuffer, name);
        }
        0x8CAA => {
            let name = c.st.read_fb;
            return handle_or_null(c, Kind::Framebuffer, name);
        }
        _ => {}
    }
    let Some(kind) = classify(pname) else {
        c.gl_error_invalid_enum();
        return Ret::Null;
    };
    match kind {
        P::Bool => {
            let mut value = 0u8;
            gl!(c, GetBooleanv(pname, &mut value));
            Ret::Bool(value != 0)
        }
        P::Bool4 => {
            let mut values = [0u8; 4];
            gl!(c, GetBooleanv(pname, values.as_mut_ptr()));
            c.bool_array(&values.map(|value| value != 0))
        }
        P::Int => {
            let mut value = 0i32;
            gl!(c, GetIntegerv(pname, &mut value));
            // The default framebuffer is `BACK` to the page, not attachment 0.
            if (0x8825..=0x8834).contains(&pname) || pname == 0x0C02 {
                let default_bound = if pname == 0x0C02 {
                    c.st.read_fb == 0
                } else {
                    c.st.draw_fb == 0
                };
                if default_bound && value == 0x8CE0 {
                    value = 0x0405;
                }
            }
            Ret::Int(value)
        }
        P::Int2 => {
            let mut values = [0i32; 2];
            gl!(c, GetIntegerv(pname, values.as_mut_ptr()));
            c.i32_array(&values)
        }
        P::Int4 => {
            let mut values = [0i32; 4];
            gl!(c, GetIntegerv(pname, values.as_mut_ptr()));
            c.i32_array(&values)
        }
        P::Float => {
            let mut value = 0f32;
            gl!(c, GetFloatv(pname, &mut value));
            Ret::Num(f64::from(value))
        }
        P::Float2 => {
            let mut values = [0f32; 2];
            gl!(c, GetFloatv(pname, values.as_mut_ptr()));
            c.f32_array(&values)
        }
        P::Float4 => {
            let mut values = [0f32; 4];
            gl!(c, GetFloatv(pname, values.as_mut_ptr()));
            c.f32_array(&values)
        }
        P::Int64 => {
            let mut value = 0i64;
            if pname != 0x9247 {
                gl!(c, GetInteger64v(pname, &mut value));
            }
            Ret::Num(value as f64)
        }
        P::Handle(kind) => {
            let mut name = 0i32;
            gl!(c, GetIntegerv(pname, &mut name));
            handle_or_null(c, kind, name as u32)
        }
    }
}

fn handle_or_null<'s>(c: &mut Call<'_, 's, '_>, kind: Kind, name: u32) -> Ret<'s> {
    c.find_handle(kind, name)
}

/// `getIndexedParameter(target, index)` for uniform-buffer and
/// transform-feedback bindings.
pub(super) fn get_indexed_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let index = c.u32(1);
    match target {
        0x8A28 | 0x8C8F => {
            let mut name = 0i32;
            gl!(c, GetIntegeri_v(target, index, &mut name));
            c.find_handle(Kind::Buffer, name as u32)
        }
        _ => {
            c.gl_error_invalid_enum();
            Ret::Null
        }
    }
}

pub(super) fn is_enabled<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let capability = c.u32(0);
    Ret::Bool(gl!(c, IsEnabled(capability)) != 0)
}

pub(super) fn get_error<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if c.st.lost {
        return Ret::Uint(0);
    }
    if c.st.error != 0 {
        let error = c.st.error;
        c.st.error = 0;
        return Ret::Uint(error);
    }
    Ret::Uint(gl!(c, GetError()))
}

pub(super) fn get_buffer_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, pname) = (c.u32(0), c.u32(1));
    let mut value = 0i32;
    gl!(c, GetBufferParameteriv(target, pname, &mut value));
    Ret::Int(value)
}

pub(super) fn get_renderbuffer_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, pname) = (c.u32(0), c.u32(1));
    let mut value = 0i32;
    gl!(c, GetRenderbufferParameteriv(target, pname, &mut value));
    Ret::Int(value)
}

pub(super) fn get_tex_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, pname) = (c.u32(0), c.u32(1));
    // Max anisotropy and LOD clamps are floats, everything else is an enum or int.
    if matches!(pname, 0x84FE | 0x813A | 0x813B) {
        let mut value = 0f32;
        gl!(c, GetTexParameterfv(target, pname, &mut value));
        return Ret::Num(f64::from(value));
    }
    let mut value = 0i32;
    gl!(c, GetTexParameteriv(target, pname, &mut value));
    if pname == 0x912F {
        return Ret::Bool(value != 0);
    }
    Ret::Int(value)
}

pub(super) fn get_vertex_attrib<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (index, pname) = (c.u32(0), c.u32(1));
    match pname {
        0x8626 => {
            let mut values = [0f32; 4];
            gl!(c, GetVertexAttribfv(index, pname, values.as_mut_ptr()));
            c.f32_array(&values)
        }
        0x889F => {
            let mut name = 0i32;
            gl!(c, GetVertexAttribiv(index, pname, &mut name));
            c.find_handle(Kind::Buffer, name as u32)
        }
        0x8622 | 0x886A | 0x88FD => {
            let mut value = 0i32;
            gl!(c, GetVertexAttribiv(index, pname, &mut value));
            Ret::Bool(value != 0)
        }
        0x8623 | 0x8624 | 0x8625 | 0x88FE => {
            let mut value = 0i32;
            gl!(c, GetVertexAttribiv(index, pname, &mut value));
            Ret::Int(value)
        }
        _ => {
            c.gl_error_invalid_enum();
            Ret::Null
        }
    }
}

pub(super) fn get_vertex_attrib_offset<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (index, pname) = (c.u32(0), c.u32(1));
    let mut pointer: *mut std::ffi::c_void = std::ptr::null_mut();
    gl!(c, GetVertexAttribPointerv(index, pname, &mut pointer));
    Ret::Num(pointer as usize as f64)
}

pub(super) fn get_internalformat_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (target, internalformat, pname) = (c.u32(0), c.u32(1), c.u32(2));
    // SAMPLES (0x80A9) is the only query WebGL 2 defines.
    if pname != 0x80A9 {
        c.gl_error_invalid_enum();
        return Ret::Null;
    }
    let mut count = 0i32;
    gl!(c, GetInternalformativ(target, internalformat, 0x9380, 1, &mut count));
    let mut samples = vec![0i32; count.max(0) as usize];
    if !samples.is_empty() {
        gl!(
            c,
            GetInternalformativ(target, internalformat, pname, count, samples.as_mut_ptr())
        );
    }
    c.i32_array(&samples)
}
