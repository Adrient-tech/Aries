//! WebGL methods that map directly onto GL state, buffers, shaders, programs,
//! uniforms and draw calls.

use std::ffi::{CString, c_char, c_void};

use super::call::{Call, Ret, gl, simple, uniform_scalar};
use super::state::Kind;

// --- Plain state setters ------------------------------------------------

simple!(active_texture, ActiveTexture, (u32));
simple!(blend_color, BlendColor, (f32, f32, f32, f32));
simple!(blend_equation, BlendEquation, (u32));
simple!(blend_equation_separate, BlendEquationSeparate, (u32, u32));
simple!(blend_func, BlendFunc, (u32, u32));
simple!(blend_func_separate, BlendFuncSeparate, (u32, u32, u32, u32));
simple!(clear_color, ClearColor, (f32, f32, f32, f32));
simple!(clear_depth, ClearDepthf, (f32));
simple!(clear_stencil, ClearStencil, (i32));
simple!(color_mask, ColorMask, (u8, u8, u8, u8));
simple!(cull_face, CullFace, (u32));
simple!(depth_func, DepthFunc, (u32));
simple!(depth_mask, DepthMask, (u8));
simple!(depth_range, DepthRangef, (f32, f32));
simple!(disable, Disable, (u32));
simple!(enable, Enable, (u32));
simple!(disable_vertex_attrib_array, DisableVertexAttribArray, (u32));
simple!(enable_vertex_attrib_array, EnableVertexAttribArray, (u32));
simple!(front_face, FrontFace, (u32));
simple!(hint, Hint, (u32, u32));
simple!(line_width, LineWidth, (f32));
simple!(polygon_offset, PolygonOffset, (f32, f32));
simple!(sample_coverage, SampleCoverage, (f32, u8));
simple!(scissor, Scissor, (i32, i32, i32, i32));
simple!(stencil_func, StencilFunc, (u32, i32, u32));
simple!(stencil_func_separate, StencilFuncSeparate, (u32, u32, i32, u32));
simple!(stencil_mask, StencilMask, (u32));
simple!(stencil_mask_separate, StencilMaskSeparate, (u32, u32));
simple!(stencil_op, StencilOp, (u32, u32, u32));
simple!(stencil_op_separate, StencilOpSeparate, (u32, u32, u32, u32));
simple!(viewport, Viewport, (i32, i32, i32, i32));
simple!(flush, Flush, ());
simple!(finish, Finish, ());
simple!(vertex_attrib_1f, VertexAttrib1f, (u32, f32));
simple!(vertex_attrib_2f, VertexAttrib2f, (u32, f32, f32));
simple!(vertex_attrib_3f, VertexAttrib3f, (u32, f32, f32, f32));
simple!(vertex_attrib_4f, VertexAttrib4f, (u32, f32, f32, f32, f32));
simple!(vertex_attrib_divisor, VertexAttribDivisor, (u32, u32));
simple!(vertex_attrib_i4i, VertexAttribI4i, (u32, i32, i32, i32, i32));
simple!(vertex_attrib_i4ui, VertexAttribI4ui, (u32, u32, u32, u32, u32));
simple!(generate_mipmap, GenerateMipmap, (u32));
simple!(tex_parameterf, TexParameterf, (u32, u32, f32));
simple!(tex_parameteri, TexParameteri, (u32, u32, i32));
simple!(copy_buffer_sub_data, CopyBufferSubData, (u32, u32, isize, isize, isize));
simple!(copy_tex_image_2d, CopyTexImage2D, (u32, i32, u32, i32, i32, i32, i32, i32));
simple!(copy_tex_sub_image_2d, CopyTexSubImage2D, (u32, i32, i32, i32, i32, i32, i32, i32));
simple!(
    copy_tex_sub_image_3d,
    CopyTexSubImage3D,
    (u32, i32, i32, i32, i32, i32, i32, i32, i32)
);
simple!(sampler_parameteri, SamplerParameteri, (u32, u32, i32));
simple!(sampler_parameterf, SamplerParameterf, (u32, u32, f32));
simple!(begin_transform_feedback, BeginTransformFeedback, (u32));
simple!(end_transform_feedback, EndTransformFeedback, ());
simple!(pause_transform_feedback, PauseTransformFeedback, ());
simple!(resume_transform_feedback, ResumeTransformFeedback, ());
simple!(begin_query, BeginQuery, (u32, u32));
simple!(end_query, EndQuery, (u32));

uniform_scalar!(uniform_1f, Uniform1f, (f32));
uniform_scalar!(uniform_2f, Uniform2f, (f32, f32));
uniform_scalar!(uniform_3f, Uniform3f, (f32, f32, f32));
uniform_scalar!(uniform_4f, Uniform4f, (f32, f32, f32, f32));
uniform_scalar!(uniform_1i, Uniform1i, (i32));
uniform_scalar!(uniform_2i, Uniform2i, (i32, i32));
uniform_scalar!(uniform_3i, Uniform3i, (i32, i32, i32));
uniform_scalar!(uniform_4i, Uniform4i, (i32, i32, i32, i32));
uniform_scalar!(uniform_1ui, Uniform1ui, (u32));
uniform_scalar!(uniform_2ui, Uniform2ui, (u32, u32));
uniform_scalar!(uniform_3ui, Uniform3ui, (u32, u32, u32));
uniform_scalar!(uniform_4ui, Uniform4ui, (u32, u32, u32, u32));

pub(super) fn pixel_store_i<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (pname, param) = (c.u32(0), c.i32(1));
    match pname {
        0x9240 => c.st.unpack_flip_y = param != 0,
        0x9241 => c.st.unpack_premultiply = param != 0,
        // Color-space conversion is not applied; the default is the only
        // value that keeps pixels unchanged.
        0x9243 => {}
        _ => {
            match pname {
                0x0CF5 => c.st.unpack_alignment = param,
                0x0CF2 => c.st.unpack_row_length = param,
                0x806E => c.st.unpack_image_height = param,
                0x0CF4 => c.st.unpack_skip_pixels = param,
                0x0CF3 => c.st.unpack_skip_rows = param,
                0x806D => c.st.unpack_skip_images = param,
                _ => {}
            }
            gl!(c, PixelStorei(pname, param));
        }
    }
    Ret::Undefined
}

// --- Vertex attributes --------------------------------------------------

pub(super) fn vertex_attrib_pointer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let index = c.u32(0);
    let size = c.i32(1);
    let attribute_type = c.u32(2);
    let normalized = u8::from(c.bool(3));
    let stride = c.i32(4);
    let offset = c.f64(5).max(0.0) as usize;
    gl!(
        c,
        VertexAttribPointer(
            index,
            size,
            attribute_type,
            normalized,
            stride,
            offset as *const c_void
        )
    );
    Ret::Undefined
}

pub(super) fn vertex_attrib_i_pointer<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let index = c.u32(0);
    let size = c.i32(1);
    let attribute_type = c.u32(2);
    let stride = c.i32(3);
    let offset = c.f64(4).max(0.0) as usize;
    gl!(
        c,
        VertexAttribIPointer(index, size, attribute_type, stride, offset as *const c_void)
    );
    Ret::Undefined
}

pub(super) fn vertex_attrib_fv<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let index = c.u32(0);
    let Some(values) = c.f32s(1) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    match values.len() {
        1 => gl!(c, VertexAttrib1fv(index, values.as_ptr())),
        2 => gl!(c, VertexAttrib2fv(index, values.as_ptr())),
        3 => gl!(c, VertexAttrib3fv(index, values.as_ptr())),
        4 => gl!(c, VertexAttrib4fv(index, values.as_ptr())),
        _ => c.gl_error_invalid_value(),
    }
    Ret::Undefined
}

pub(super) fn vertex_attrib_i4iv<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let index = c.u32(0);
    match c.i32s(1) {
        Some(values) if values.len() >= 4 => gl!(c, VertexAttribI4iv(index, values.as_ptr())),
        _ => c.gl_error_invalid_value(),
    }
    Ret::Undefined
}

pub(super) fn vertex_attrib_i4uiv<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let index = c.u32(0);
    match c.u32s(1) {
        Some(values) if values.len() >= 4 => gl!(c, VertexAttribI4uiv(index, values.as_ptr())),
        _ => c.gl_error_invalid_value(),
    }
    Ret::Undefined
}

// --- Buffers -------------------------------------------------------------

/// Apply WebGL 2's optional `srcOffset`/`length` (in elements) to a byte copy.
fn element_window(c: &mut Call<'_, '_, '_>, bytes: &super::call::Bytes, offset_arg: i32) -> Option<(usize, usize)> {
    let element = bytes.element.max(1);
    let offset = if c.argc() > offset_arg { c.f64(offset_arg).max(0.0) as usize } else { 0 };
    let length = if c.argc() > offset_arg + 1 { c.f64(offset_arg + 1).max(0.0) as usize } else { 0 };
    let start = offset.checked_mul(element)?;
    if start > bytes.data.len() {
        return None;
    }
    let available = bytes.data.len() - start;
    let count = if length == 0 { available } else { length.checked_mul(element)? };
    (count <= available).then_some((start, count))
}

pub(super) fn buffer_data<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let usage = c.u32(2);
    let source = c.val(1);
    if source.is_number() || source.is_number_object() {
        let size = c.f64(1);
        if !(0.0..=2_147_483_647.0).contains(&size) {
            c.gl_error_invalid_value();
            return Ret::Undefined;
        }
        gl!(c, BufferData(target, size as isize, std::ptr::null(), usage));
        return Ret::Undefined;
    }
    let Some(bytes) = c.bytes(1) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    let Some((start, count)) = element_window(c, &bytes, 3) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    let pointer = bytes.data[start..].as_ptr();
    gl!(c, BufferData(target, count as isize, pointer.cast(), usage));
    Ret::Undefined
}

pub(super) fn buffer_sub_data<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let offset = c.f64(1);
    let Some(bytes) = c.bytes(2) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    let Some((start, count)) = element_window(c, &bytes, 3) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    if offset < 0.0 {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    }
    let pointer = bytes.data[start..].as_ptr();
    gl!(c, BufferSubData(target, offset as isize, count as isize, pointer.cast()));
    Ret::Undefined
}

/// `getBufferSubData(target, srcByteOffset, dstBuffer[, dstOffset, length])`.
pub(super) fn get_buffer_sub_data<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let target = c.u32(0);
    let source_offset = c.f64(1).max(0.0) as usize;
    let view_length = c.view_byte_length(2);
    let element = c.bytes(2).map_or(1, |bytes| bytes.element.max(1));
    let destination_offset = if c.argc() > 3 { c.f64(3).max(0.0) as usize * element } else { 0 };
    let mut length = if c.argc() > 4 { c.f64(4).max(0.0) as usize * element } else { 0 };
    if destination_offset > view_length {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    }
    if length == 0 {
        length = view_length - destination_offset;
    }
    if length > view_length - destination_offset || length == 0 {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    }
    // GLES 3.0 has no glGetBufferSubData; map the range for reading instead.
    let mapped = gl!(c, MapBufferRange(target, source_offset as isize, length as isize, 0x0001));
    if mapped.is_null() {
        c.gl_error_invalid_operation();
        return Ret::Undefined;
    }
    // SAFETY: GL mapped `length` readable bytes at `mapped`.
    let data = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), length) }.to_vec();
    gl!(c, UnmapBuffer(target));
    c.write_into_view(2, destination_offset, &data);
    Ret::Undefined
}

// --- Shaders and programs ---------------------------------------------

pub(super) fn create_shader<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let shader_type = c.u32(0);
    let name = gl!(c, CreateShader(shader_type));
    if name == 0 {
        c.gl_error_invalid_enum();
        return Ret::Null;
    }
    Ret::Val(c.new_handle(Kind::Shader, name).into())
}

pub(super) fn create_program<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let name = gl!(c, CreateProgram());
    if name == 0 {
        return Ret::Null;
    }
    Ret::Val(c.new_handle(Kind::Program, name).into())
}

pub(super) fn delete_shader<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(name) = c.handle(0, Kind::Shader) else {
        return Ret::Undefined;
    };
    if name != 0 {
        gl!(c, DeleteShader(name));
        c.st.shader_sources.remove(&name);
        c.forget(Kind::Shader, name);
    }
    Ret::Undefined
}

pub(super) fn delete_program<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(name) = c.handle(0, Kind::Program) else {
        return Ret::Undefined;
    };
    if name != 0 {
        gl!(c, DeleteProgram(name));
        c.forget(Kind::Program, name);
    }
    Ret::Undefined
}

pub(super) fn shader_source<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(shader) = c.handle(0, Kind::Shader) else {
        return Ret::Undefined;
    };
    let source = c.string(1);
    if shader == 0 {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    }
    let pointer = source.as_ptr().cast::<c_char>();
    let length = source.len() as i32;
    gl!(c, ShaderSource(shader, 1, &pointer, &length));
    c.st.shader_sources.insert(shader, source);
    Ret::Undefined
}

pub(super) fn get_shader_source<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(shader) = c.handle(0, Kind::Shader) else {
        return Ret::Null;
    };
    match c.st.shader_sources.get(&shader) {
        Some(source) => Ret::Str(source.clone()),
        None => Ret::Null,
    }
}

pub(super) fn compile_shader<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let Some(shader) = c.handle(0, Kind::Shader) {
        gl!(c, CompileShader(shader));
    }
    Ret::Undefined
}

pub(super) fn attach_shader<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let (Some(program), Some(shader)) = (c.handle(0, Kind::Program), c.handle(1, Kind::Shader)) {
        gl!(c, AttachShader(program, shader));
    }
    Ret::Undefined
}

pub(super) fn detach_shader<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let (Some(program), Some(shader)) = (c.handle(0, Kind::Program), c.handle(1, Kind::Shader)) {
        gl!(c, DetachShader(program, shader));
    }
    Ret::Undefined
}

pub(super) fn link_program<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let Some(program) = c.handle(0, Kind::Program) {
        gl!(c, LinkProgram(program));
    }
    Ret::Undefined
}

pub(super) fn validate_program<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let Some(program) = c.handle(0, Kind::Program) {
        gl!(c, ValidateProgram(program));
    }
    Ret::Undefined
}

pub(super) fn use_program<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let Some(program) = c.handle(0, Kind::Program) {
        gl!(c, UseProgram(program));
    }
    Ret::Undefined
}

pub(super) fn get_shader_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(shader) = c.handle(0, Kind::Shader) else {
        return Ret::Null;
    };
    let pname = c.u32(1);
    match pname {
        0x8B80 | 0x8B81 => {
            let mut value = 0i32;
            gl!(c, GetShaderiv(shader, pname, &mut value));
            Ret::Bool(value != 0)
        }
        0x8B4F => {
            let mut value = 0i32;
            gl!(c, GetShaderiv(shader, pname, &mut value));
            Ret::Int(value)
        }
        // KHR_parallel_shader_compile: compilation is synchronous here.
        0x91B1 => Ret::Bool(true),
        _ => {
            c.gl_error_invalid_enum();
            Ret::Null
        }
    }
}

pub(super) fn get_program_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let pname = c.u32(1);
    match pname {
        0x8B80 | 0x8B82 | 0x8B83 => {
            let mut value = 0i32;
            gl!(c, GetProgramiv(program, pname, &mut value));
            Ret::Bool(value != 0)
        }
        0x8B85 | 0x8B86 | 0x8B89 | 0x8A36 | 0x8C7F | 0x8C83 => {
            let mut value = 0i32;
            gl!(c, GetProgramiv(program, pname, &mut value));
            Ret::Int(value)
        }
        0x91B1 => Ret::Bool(true),
        _ => {
            c.gl_error_invalid_enum();
            Ret::Null
        }
    }
}

fn info_log(c: &mut Call<'_, '_, '_>, program: bool, name: u32) -> String {
    let mut length = 0i32;
    if program {
        gl!(c, GetProgramiv(name, 0x8B84, &mut length));
    } else {
        gl!(c, GetShaderiv(name, 0x8B84, &mut length));
    }
    if length <= 1 {
        return String::new();
    }
    let mut buffer = vec![0 as c_char; length as usize];
    let mut written = 0i32;
    if program {
        gl!(c, GetProgramInfoLog(name, length, &mut written, buffer.as_mut_ptr()));
    } else {
        gl!(c, GetShaderInfoLog(name, length, &mut written, buffer.as_mut_ptr()));
    }
    c_chars_to_string(&buffer, written.max(0) as usize)
}

pub(super) fn c_chars_to_string(buffer: &[c_char], length: usize) -> String {
    let length = length.min(buffer.len());
    let bytes: Vec<u8> = buffer[..length].iter().map(|byte| *byte as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(super) fn get_shader_info_log<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    match c.handle(0, Kind::Shader) {
        Some(shader) if shader != 0 => Ret::Str(info_log(c, false, shader)),
        _ => Ret::Null,
    }
}

pub(super) fn get_program_info_log<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    match c.handle(0, Kind::Program) {
        Some(program) if program != 0 => Ret::Str(info_log(c, true, program)),
        _ => Ret::Null,
    }
}

pub(super) fn get_shader_precision_format<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (shader_type, precision_type) = (c.u32(0), c.u32(1));
    let mut range = [0i32; 2];
    let mut precision = 0i32;
    gl!(
        c,
        GetShaderPrecisionFormat(shader_type, precision_type, range.as_mut_ptr(), &mut precision)
    );
    let range_min = v8::Integer::new(c.scope, range[0]).into();
    let range_max = v8::Integer::new(c.scope, range[1]).into();
    let precision = v8::Integer::new(c.scope, precision).into();
    let object = c.info_object(
        "WebGLShaderPrecisionFormat",
        &[("rangeMin", range_min), ("rangeMax", range_max), ("precision", precision)],
    );
    Ret::Val(object.into())
}

fn c_string(text: &str) -> Option<CString> {
    CString::new(text).ok()
}

pub(super) fn bind_attrib_location<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Undefined;
    };
    let index = c.u32(1);
    let name = c.string(2);
    if let Some(name) = c_string(&name) {
        gl!(c, BindAttribLocation(program, index, name.as_ptr()));
    } else {
        c.gl_error_invalid_value();
    }
    Ret::Undefined
}

pub(super) fn get_attrib_location<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Int(-1);
    };
    let name = c.string(1);
    match c_string(&name) {
        Some(name) => Ret::Int(gl!(c, GetAttribLocation(program, name.as_ptr()))),
        None => Ret::Int(-1),
    }
}

pub(super) fn get_frag_data_location<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Int(-1);
    };
    let name = c.string(1);
    match c_string(&name) {
        Some(name) => Ret::Int(gl!(c, GetFragDataLocation(program, name.as_ptr()))),
        None => Ret::Int(-1),
    }
}

pub(super) fn get_uniform_location<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let name = c.string(1);
    let Some(name) = c_string(&name) else {
        return Ret::Null;
    };
    let location = gl!(c, GetUniformLocation(program, name.as_ptr()));
    if location < 0 {
        return Ret::Null;
    }
    // Stored as location + 1 so that a null handle (0) is distinct from
    // location 0.
    Ret::Val(c.new_handle(Kind::UniformLocation, location as u32 + 1).into())
}

fn active_info<'s>(c: &mut Call<'_, 's, '_>, uniform: bool) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let index = c.u32(1);
    let mut buffer = vec![0 as c_char; 256];
    let mut length = 0i32;
    let mut size = 0i32;
    let mut value_type = 0u32;
    if uniform {
        gl!(
            c,
            GetActiveUniform(program, index, 256, &mut length, &mut size, &mut value_type, buffer.as_mut_ptr())
        );
    } else {
        gl!(
            c,
            GetActiveAttrib(program, index, 256, &mut length, &mut size, &mut value_type, buffer.as_mut_ptr())
        );
    }
    if length <= 0 && size == 0 {
        c.gl_error_invalid_value();
        return Ret::Null;
    }
    let name = c_chars_to_string(&buffer, length.max(0) as usize);
    let name = c.new_string(&name);
    let size = v8::Integer::new(c.scope, size).into();
    let value_type = v8::Integer::new_from_unsigned(c.scope, value_type).into();
    let object = c.info_object(
        "WebGLActiveInfo",
        &[("name", name), ("size", size), ("type", value_type)],
    );
    Ret::Val(object.into())
}

pub(super) fn get_active_uniform<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    active_info(c, true)
}

pub(super) fn get_active_attrib<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    active_info(c, false)
}

pub(super) fn get_uniform_block_index<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Uint(0xFFFF_FFFF);
    };
    let name = c.string(1);
    match c_string(&name) {
        Some(name) => Ret::Uint(gl!(c, GetUniformBlockIndex(program, name.as_ptr()))),
        None => Ret::Uint(0xFFFF_FFFF),
    }
}

pub(super) fn uniform_block_binding<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    if let Some(program) = c.handle(0, Kind::Program) {
        let (index, binding) = (c.u32(1), c.u32(2));
        gl!(c, UniformBlockBinding(program, index, binding));
    }
    Ret::Undefined
}

pub(super) fn get_active_uniform_block_name<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let index = c.u32(1);
    let mut buffer = vec![0 as c_char; 256];
    let mut length = 0i32;
    gl!(c, GetActiveUniformBlockName(program, index, 256, &mut length, buffer.as_mut_ptr()));
    Ret::Str(c_chars_to_string(&buffer, length.max(0) as usize))
}

pub(super) fn get_active_uniform_block_parameter<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let (index, pname) = (c.u32(1), c.u32(2));
    match pname {
        // UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES
        0x8A43 => {
            let mut count = 0i32;
            gl!(c, GetActiveUniformBlockiv(program, index, 0x8A42, &mut count));
            let mut indices = vec![0i32; count.max(0) as usize];
            if !indices.is_empty() {
                gl!(c, GetActiveUniformBlockiv(program, index, pname, indices.as_mut_ptr()));
            }
            let indices: Vec<u32> = indices.into_iter().map(|value| value as u32).collect();
            c.u32_array(&indices)
        }
        0x8A44 | 0x8A46 => {
            let mut value = 0i32;
            gl!(c, GetActiveUniformBlockiv(program, index, pname, &mut value));
            Ret::Bool(value != 0)
        }
        0x8A3F | 0x8A40 | 0x8A42 => {
            let mut value = 0i32;
            gl!(c, GetActiveUniformBlockiv(program, index, pname, &mut value));
            Ret::Int(value)
        }
        _ => {
            c.gl_error_invalid_enum();
            Ret::Null
        }
    }
}

pub(super) fn get_uniform_indices<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let Some(names) = c.strings(1) else {
        c.gl_error_invalid_value();
        return Ret::Null;
    };
    let owned: Vec<CString> = names.iter().filter_map(|name| c_string(name)).collect();
    if owned.len() != names.len() {
        c.gl_error_invalid_value();
        return Ret::Null;
    }
    let pointers: Vec<*const c_char> = owned.iter().map(|name| name.as_ptr()).collect();
    let mut indices = vec![0u32; owned.len()];
    gl!(c, GetUniformIndices(program, owned.len() as i32, pointers.as_ptr(), indices.as_mut_ptr()));
    // INVALID_INDEX comes back as undefined for unknown names.
    let items: Vec<v8::Local<'s, v8::Value>> = indices
        .iter()
        .map(|index| {
            if *index == 0xFFFF_FFFF {
                v8::undefined(c.scope).into()
            } else {
                v8::Integer::new_from_unsigned(c.scope, *index).into()
            }
        })
        .collect();
    Ret::Val(v8::Array::new_with_elements(c.scope, &items).into())
}

pub(super) fn get_active_uniforms<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let Some(indices) = c.u32s(1) else {
        c.gl_error_invalid_value();
        return Ret::Null;
    };
    let pname = c.u32(2);
    let mut values = vec![0i32; indices.len()];
    gl!(
        c,
        GetActiveUniformsiv(program, indices.len() as i32, indices.as_ptr(), pname, values.as_mut_ptr())
    );
    if pname == 0x8A3E {
        let flags: Vec<bool> = values.iter().map(|value| *value != 0).collect();
        return c.bool_array(&flags);
    }
    let items: Vec<v8::Local<'s, v8::Value>> =
        values.iter().map(|value| v8::Integer::new(c.scope, *value).into()).collect();
    Ret::Val(v8::Array::new_with_elements(c.scope, &items).into())
}

pub(super) fn transform_feedback_varyings<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Undefined;
    };
    let Some(names) = c.strings(1) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    let mode = c.u32(2);
    let owned: Vec<CString> = names.iter().filter_map(|name| c_string(name)).collect();
    let pointers: Vec<*const c_char> = owned.iter().map(|name| name.as_ptr()).collect();
    gl!(c, TransformFeedbackVaryings(program, owned.len() as i32, pointers.as_ptr(), mode));
    Ret::Undefined
}

pub(super) fn get_transform_feedback_varying<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let index = c.u32(1);
    let mut buffer = vec![0 as c_char; 256];
    let mut length = 0i32;
    let mut size = 0i32;
    let mut value_type = 0u32;
    gl!(
        c,
        GetTransformFeedbackVarying(program, index, 256, &mut length, &mut size, &mut value_type, buffer.as_mut_ptr())
    );
    let name = c_chars_to_string(&buffer, length.max(0) as usize);
    let name = c.new_string(&name);
    let size = v8::Integer::new(c.scope, size).into();
    let value_type = v8::Integer::new_from_unsigned(c.scope, value_type).into();
    let object = c.info_object(
        "WebGLActiveInfo",
        &[("name", name), ("size", size), ("type", value_type)],
    );
    Ret::Val(object.into())
}

/// `getUniform(program, location)` for float/int/bool scalars, vectors and
/// matrices.
pub(super) fn get_uniform<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let Some(program) = c.handle(0, Kind::Program) else {
        return Ret::Null;
    };
    let Some(location) = c.location(1) else {
        c.gl_error_invalid_operation();
        return Ret::Null;
    };
    // Find the active uniform whose location matches, to learn its type.
    let mut count = 0i32;
    gl!(c, GetProgramiv(program, 0x8B86, &mut count));
    let mut value_type = 0u32;
    for index in 0..count.max(0) as u32 {
        let mut buffer = vec![0 as c_char; 256];
        let mut length = 0i32;
        let mut size = 0i32;
        let mut candidate_type = 0u32;
        gl!(
            c,
            GetActiveUniform(program, index, 256, &mut length, &mut size, &mut candidate_type, buffer.as_mut_ptr())
        );
        let name = c_chars_to_string(&buffer, length.max(0) as usize);
        if let Some(name) = c_string(&name)
            && gl!(c, GetUniformLocation(program, name.as_ptr())) == location
        {
            value_type = candidate_type;
            break;
        }
    }
    let (components, kind) = match value_type {
        0x1406 => (1, 'f'),
        0x8B50 => (2, 'f'),
        0x8B51 => (3, 'f'),
        0x8B52 => (4, 'f'),
        0x1404 | 0x8B5E | 0x8B60 | 0x8B5F | 0x8DC1 => (1, 'i'),
        0x8B53 => (2, 'i'),
        0x8B54 => (3, 'i'),
        0x8B55 => (4, 'i'),
        0x1405 => (1, 'u'),
        0x8DC6 => (2, 'u'),
        0x8DC7 => (3, 'u'),
        0x8DC8 => (4, 'u'),
        0x8B56 => (1, 'b'),
        0x8B57 => (2, 'b'),
        0x8B58 => (3, 'b'),
        0x8B59 => (4, 'b'),
        0x8B5A => (4, 'f'),
        0x8B5B => (9, 'f'),
        0x8B5C => (16, 'f'),
        _ => {
            c.gl_error_invalid_operation();
            return Ret::Null;
        }
    };
    let scalar = components == 1 && !matches!(value_type, 0x8B5A..=0x8B5C);
    match kind {
        'f' => {
            let mut values = vec![0f32; components];
            gl!(c, GetUniformfv(program, location, values.as_mut_ptr()));
            if scalar { Ret::Num(f64::from(values[0])) } else { c.f32_array(&values) }
        }
        'i' => {
            let mut values = vec![0i32; components];
            gl!(c, GetUniformiv(program, location, values.as_mut_ptr()));
            if scalar { Ret::Int(values[0]) } else { c.i32_array(&values) }
        }
        'u' => {
            let mut values = vec![0u32; components];
            gl!(c, GetUniformuiv(program, location, values.as_mut_ptr()));
            if scalar { Ret::Uint(values[0]) } else { c.u32_array(&values) }
        }
        _ => {
            let mut values = vec![0i32; components];
            gl!(c, GetUniformiv(program, location, values.as_mut_ptr()));
            if scalar {
                Ret::Bool(values[0] != 0)
            } else {
                let flags: Vec<bool> = values.iter().map(|value| *value != 0).collect();
                c.bool_array(&flags)
            }
        }
    }
}

// --- Uniform arrays -------------------------------------------------------

/// Apply WebGL 2's optional `srcOffset`/`srcLength` to a uniform array and
/// check that it holds whole elements.
fn uniform_window<T: Copy>(
    c: &mut Call<'_, '_, '_>,
    values: Vec<T>,
    offset_arg: i32,
    components: usize,
) -> Option<Vec<T>> {
    let offset = if c.argc() > offset_arg { c.f64(offset_arg).max(0.0) as usize } else { 0 };
    let length = if c.argc() > offset_arg + 1 { c.f64(offset_arg + 1).max(0.0) as usize } else { 0 };
    if offset > values.len() {
        return None;
    }
    let available = values.len() - offset;
    let count = if length == 0 { available } else { length };
    if count > available || count == 0 || count % components != 0 {
        return None;
    }
    Some(values[offset..offset + count].to_vec())
}

macro_rules! uniform_vector {
    ($name:ident, $function:ident, $reader:ident, $components:expr) => {
        pub(super) fn $name<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
            let Some(location) = c.location(0) else {
                return Ret::Undefined;
            };
            let Some(values) = c.$reader(1) else {
                c.gl_error_invalid_value();
                return Ret::Undefined;
            };
            let Some(values) = uniform_window(c, values, 2, $components) else {
                c.gl_error_invalid_value();
                return Ret::Undefined;
            };
            let count = (values.len() / $components) as i32;
            gl!(c, $function(location, count, values.as_ptr()));
            Ret::Undefined
        }
    };
}

uniform_vector!(uniform_1fv, Uniform1fv, f32s, 1);
uniform_vector!(uniform_2fv, Uniform2fv, f32s, 2);
uniform_vector!(uniform_3fv, Uniform3fv, f32s, 3);
uniform_vector!(uniform_4fv, Uniform4fv, f32s, 4);
uniform_vector!(uniform_1iv, Uniform1iv, i32s, 1);
uniform_vector!(uniform_2iv, Uniform2iv, i32s, 2);
uniform_vector!(uniform_3iv, Uniform3iv, i32s, 3);
uniform_vector!(uniform_4iv, Uniform4iv, i32s, 4);
uniform_vector!(uniform_1uiv, Uniform1uiv, u32s, 1);
uniform_vector!(uniform_2uiv, Uniform2uiv, u32s, 2);
uniform_vector!(uniform_3uiv, Uniform3uiv, u32s, 3);
uniform_vector!(uniform_4uiv, Uniform4uiv, u32s, 4);

macro_rules! uniform_matrix {
    ($name:ident, $function:ident, $components:expr) => {
        pub(super) fn $name<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
            let Some(location) = c.location(0) else {
                return Ret::Undefined;
            };
            let transpose = u8::from(c.bool(1));
            let Some(values) = c.f32s(2) else {
                c.gl_error_invalid_value();
                return Ret::Undefined;
            };
            let Some(values) = uniform_window(c, values, 3, $components) else {
                c.gl_error_invalid_value();
                return Ret::Undefined;
            };
            let count = (values.len() / $components) as i32;
            gl!(c, $function(location, count, transpose, values.as_ptr()));
            Ret::Undefined
        }
    };
}

uniform_matrix!(uniform_matrix_2fv, UniformMatrix2fv, 4);
uniform_matrix!(uniform_matrix_3fv, UniformMatrix3fv, 9);
uniform_matrix!(uniform_matrix_4fv, UniformMatrix4fv, 16);
uniform_matrix!(uniform_matrix_2x3fv, UniformMatrix2x3fv, 6);
uniform_matrix!(uniform_matrix_2x4fv, UniformMatrix2x4fv, 8);
uniform_matrix!(uniform_matrix_3x2fv, UniformMatrix3x2fv, 6);
uniform_matrix!(uniform_matrix_3x4fv, UniformMatrix3x4fv, 12);
uniform_matrix!(uniform_matrix_4x2fv, UniformMatrix4x2fv, 8);
uniform_matrix!(uniform_matrix_4x3fv, UniformMatrix4x3fv, 12);

// --- Drawing -----------------------------------------------------------

/// Drawing to the canvas: start a fresh buffer after a presented frame when
/// `preserveDrawingBuffer` is false, and mark the canvas as changed.
pub(super) fn begin_draw(c: &mut Call<'_, '_, '_>) {
    if c.st.draw_fb == 0 {
        c.st.ctx.begin_default_framebuffer_write();
    }
}

pub(super) fn draw_arrays<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (mode, first, count) = (c.u32(0), c.i32(1), c.i32(2));
    begin_draw(c);
    gl!(c, DrawArrays(mode, first, count));
    Ret::Undefined
}

pub(super) fn draw_elements<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (mode, count, element_type) = (c.u32(0), c.i32(1), c.u32(2));
    let offset = c.f64(3).max(0.0) as usize;
    begin_draw(c);
    gl!(c, DrawElements(mode, count, element_type, offset as *const c_void));
    Ret::Undefined
}

pub(super) fn draw_arrays_instanced<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (mode, first, count, instances) = (c.u32(0), c.i32(1), c.i32(2), c.i32(3));
    begin_draw(c);
    gl!(c, DrawArraysInstanced(mode, first, count, instances));
    Ret::Undefined
}

pub(super) fn draw_elements_instanced<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (mode, count, element_type) = (c.u32(0), c.i32(1), c.u32(2));
    let offset = c.f64(3).max(0.0) as usize;
    let instances = c.i32(4);
    begin_draw(c);
    gl!(
        c,
        DrawElementsInstanced(mode, count, element_type, offset as *const c_void, instances)
    );
    Ret::Undefined
}

pub(super) fn draw_range_elements<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (mode, start, end, count, element_type) = (c.u32(0), c.u32(1), c.u32(2), c.i32(3), c.u32(4));
    let offset = c.f64(5).max(0.0) as usize;
    begin_draw(c);
    gl!(
        c,
        DrawRangeElements(mode, start, end, count, element_type, offset as *const c_void)
    );
    Ret::Undefined
}

pub(super) fn clear<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let mask = c.u32(0);
    begin_draw(c);
    gl!(c, Clear(mask));
    Ret::Undefined
}

pub(super) fn clear_buffer_fv<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (buffer, drawbuffer) = (c.u32(0), c.i32(1));
    let Some(values) = c.f32s(2) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    let offset = if c.argc() > 3 { c.u32(3) as usize } else { 0 };
    if values.len() < offset + if buffer == 0x1800 { 4 } else { 1 } {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    }
    begin_draw(c);
    gl!(c, ClearBufferfv(buffer, drawbuffer, values[offset..].as_ptr()));
    Ret::Undefined
}

pub(super) fn clear_buffer_iv<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (buffer, drawbuffer) = (c.u32(0), c.i32(1));
    let Some(values) = c.i32s(2) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    let offset = if c.argc() > 3 { c.u32(3) as usize } else { 0 };
    if values.len() < offset + if buffer == 0x1800 { 4 } else { 1 } {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    }
    begin_draw(c);
    gl!(c, ClearBufferiv(buffer, drawbuffer, values[offset..].as_ptr()));
    Ret::Undefined
}

pub(super) fn clear_buffer_uiv<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (buffer, drawbuffer) = (c.u32(0), c.i32(1));
    let Some(values) = c.u32s(2) else {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    };
    let offset = if c.argc() > 3 { c.u32(3) as usize } else { 0 };
    if values.len() < offset + 4 {
        c.gl_error_invalid_value();
        return Ret::Undefined;
    }
    begin_draw(c);
    gl!(c, ClearBufferuiv(buffer, drawbuffer, values[offset..].as_ptr()));
    Ret::Undefined
}

pub(super) fn clear_buffer_fi<'s>(c: &mut Call<'_, 's, '_>) -> Ret<'s> {
    let (buffer, drawbuffer) = (c.u32(0), c.i32(1));
    let depth = c.f64(2) as f32;
    let stencil = c.i32(3);
    begin_draw(c);
    gl!(c, ClearBufferfi(buffer, drawbuffer, depth, stencil));
    Ret::Undefined
}
