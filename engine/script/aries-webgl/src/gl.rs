//! Raw OpenGL ES 3.0 function table, loaded through `eglGetProcAddress`.
//!
//! WebGL 1 and 2 are thin layers over OpenGL ES 2/3, so the script binding calls
//! these functions with the same enum values the page passes in. A tiny
//! hand-declared table keeps this crate free of a GL binding dependency.
#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::ffi::{c_char, c_void};

pub type GLenum = u32;
pub type GLint = i32;
pub type GLuint = u32;
pub type GLsizei = i32;
pub type GLfloat = f32;
pub type GLboolean = u8;
pub type GLintptr = isize;
pub type GLsizeiptr = isize;
pub type GLsync = *const c_void;

macro_rules! gl_table {
    ( $( $name:ident ( $( $arg:ident : $ty:ty ),* ) $( -> $ret:ty )? ; )* ) => {
        /// One loaded GL function pointer per entry point the WebGL binding uses.
        pub struct Gl {
            $( pub $name: unsafe extern "system" fn( $( $ty ),* ) $( -> $ret )? , )*
        }

        impl Gl {
            /// Resolve every entry point. `loader` returns null for unknown names.
            pub fn load(loader: &dyn Fn(&str) -> *const c_void) -> Result<Gl, String> {
                Ok(Gl {
                    $(
                        $name: {
                            let name = concat!("gl", stringify!($name));
                            let pointer = loader(name);
                            if pointer.is_null() {
                                return Err(format!("missing GL entry point {name}"));
                            }
                            // SAFETY: the driver returned this address for `name`,
                            // whose C signature is the one declared in the table.
                            unsafe {
                                std::mem::transmute::<
                                    *const c_void,
                                    unsafe extern "system" fn( $( $ty ),* ) $( -> $ret )?,
                                >(pointer)
                            }
                        },
                    )*
                })
            }
        }
    };
}

gl_table! {
    ActiveTexture(texture: GLenum);
    AttachShader(program: GLuint, shader: GLuint);
    BeginQuery(target: GLenum, id: GLuint);
    BeginTransformFeedback(mode: GLenum);
    BindAttribLocation(program: GLuint, index: GLuint, name: *const c_char);
    BindBuffer(target: GLenum, buffer: GLuint);
    BindBufferBase(target: GLenum, index: GLuint, buffer: GLuint);
    BindBufferRange(target: GLenum, index: GLuint, buffer: GLuint, offset: GLintptr, size: GLsizeiptr);
    BindFramebuffer(target: GLenum, framebuffer: GLuint);
    BindRenderbuffer(target: GLenum, renderbuffer: GLuint);
    BindSampler(unit: GLuint, sampler: GLuint);
    BindTexture(target: GLenum, texture: GLuint);
    BindTransformFeedback(target: GLenum, id: GLuint);
    BindVertexArray(array: GLuint);
    BlendColor(r: GLfloat, g: GLfloat, b: GLfloat, a: GLfloat);
    BlendEquation(mode: GLenum);
    BlendEquationSeparate(rgb: GLenum, alpha: GLenum);
    BlendFunc(sfactor: GLenum, dfactor: GLenum);
    BlendFuncSeparate(src_rgb: GLenum, dst_rgb: GLenum, src_alpha: GLenum, dst_alpha: GLenum);
    BlitFramebuffer(sx0: GLint, sy0: GLint, sx1: GLint, sy1: GLint, dx0: GLint, dy0: GLint, dx1: GLint, dy1: GLint, mask: GLuint, filter: GLenum);
    BufferData(target: GLenum, size: GLsizeiptr, data: *const c_void, usage: GLenum);
    BufferSubData(target: GLenum, offset: GLintptr, size: GLsizeiptr, data: *const c_void);
    CheckFramebufferStatus(target: GLenum) -> GLenum;
    Clear(mask: GLuint);
    ClearBufferfi(buffer: GLenum, drawbuffer: GLint, depth: GLfloat, stencil: GLint);
    ClearBufferfv(buffer: GLenum, drawbuffer: GLint, value: *const GLfloat);
    ClearBufferiv(buffer: GLenum, drawbuffer: GLint, value: *const GLint);
    ClearBufferuiv(buffer: GLenum, drawbuffer: GLint, value: *const GLuint);
    ClearColor(r: GLfloat, g: GLfloat, b: GLfloat, a: GLfloat);
    ClearDepthf(depth: GLfloat);
    ClearStencil(s: GLint);
    ClientWaitSync(sync: GLsync, flags: GLuint, timeout: u64) -> GLenum;
    ColorMask(r: GLboolean, g: GLboolean, b: GLboolean, a: GLboolean);
    CompileShader(shader: GLuint);
    CompressedTexImage2D(target: GLenum, level: GLint, internalformat: GLenum, width: GLsizei, height: GLsizei, border: GLint, image_size: GLsizei, data: *const c_void);
    CompressedTexSubImage2D(target: GLenum, level: GLint, xoffset: GLint, yoffset: GLint, width: GLsizei, height: GLsizei, format: GLenum, image_size: GLsizei, data: *const c_void);
    CopyBufferSubData(read_target: GLenum, write_target: GLenum, read_offset: GLintptr, write_offset: GLintptr, size: GLsizeiptr);
    CopyTexImage2D(target: GLenum, level: GLint, internalformat: GLenum, x: GLint, y: GLint, width: GLsizei, height: GLsizei, border: GLint);
    CopyTexSubImage2D(target: GLenum, level: GLint, xoffset: GLint, yoffset: GLint, x: GLint, y: GLint, width: GLsizei, height: GLsizei);
    CopyTexSubImage3D(target: GLenum, level: GLint, xoffset: GLint, yoffset: GLint, zoffset: GLint, x: GLint, y: GLint, width: GLsizei, height: GLsizei);
    CreateProgram() -> GLuint;
    CreateShader(shader_type: GLenum) -> GLuint;
    CullFace(mode: GLenum);
    DeleteBuffers(n: GLsizei, buffers: *const GLuint);
    DeleteFramebuffers(n: GLsizei, framebuffers: *const GLuint);
    DeleteProgram(program: GLuint);
    DeleteQueries(n: GLsizei, ids: *const GLuint);
    DeleteRenderbuffers(n: GLsizei, renderbuffers: *const GLuint);
    DeleteSamplers(n: GLsizei, samplers: *const GLuint);
    DeleteShader(shader: GLuint);
    DeleteSync(sync: GLsync);
    DeleteTextures(n: GLsizei, textures: *const GLuint);
    DeleteTransformFeedbacks(n: GLsizei, ids: *const GLuint);
    DeleteVertexArrays(n: GLsizei, arrays: *const GLuint);
    DepthFunc(func: GLenum);
    DepthMask(flag: GLboolean);
    DepthRangef(near: GLfloat, far: GLfloat);
    DetachShader(program: GLuint, shader: GLuint);
    Disable(cap: GLenum);
    DisableVertexAttribArray(index: GLuint);
    DrawArrays(mode: GLenum, first: GLint, count: GLsizei);
    DrawArraysInstanced(mode: GLenum, first: GLint, count: GLsizei, instance_count: GLsizei);
    DrawBuffers(n: GLsizei, bufs: *const GLenum);
    DrawElements(mode: GLenum, count: GLsizei, element_type: GLenum, indices: *const c_void);
    DrawElementsInstanced(mode: GLenum, count: GLsizei, element_type: GLenum, indices: *const c_void, instance_count: GLsizei);
    DrawRangeElements(mode: GLenum, start: GLuint, end: GLuint, count: GLsizei, element_type: GLenum, indices: *const c_void);
    Enable(cap: GLenum);
    EnableVertexAttribArray(index: GLuint);
    EndQuery(target: GLenum);
    EndTransformFeedback();
    FenceSync(condition: GLenum, flags: GLuint) -> GLsync;
    Finish();
    Flush();
    FramebufferRenderbuffer(target: GLenum, attachment: GLenum, renderbuffertarget: GLenum, renderbuffer: GLuint);
    FramebufferTexture2D(target: GLenum, attachment: GLenum, textarget: GLenum, texture: GLuint, level: GLint);
    FramebufferTextureLayer(target: GLenum, attachment: GLenum, texture: GLuint, level: GLint, layer: GLint);
    FrontFace(mode: GLenum);
    GenBuffers(n: GLsizei, buffers: *mut GLuint);
    GenFramebuffers(n: GLsizei, framebuffers: *mut GLuint);
    GenQueries(n: GLsizei, ids: *mut GLuint);
    GenRenderbuffers(n: GLsizei, renderbuffers: *mut GLuint);
    GenSamplers(n: GLsizei, samplers: *mut GLuint);
    GenTextures(n: GLsizei, textures: *mut GLuint);
    GenTransformFeedbacks(n: GLsizei, ids: *mut GLuint);
    GenVertexArrays(n: GLsizei, arrays: *mut GLuint);
    GenerateMipmap(target: GLenum);
    GetActiveAttrib(program: GLuint, index: GLuint, buf_size: GLsizei, length: *mut GLsizei, size: *mut GLint, attrib_type: *mut GLenum, name: *mut c_char);
    GetActiveUniform(program: GLuint, index: GLuint, buf_size: GLsizei, length: *mut GLsizei, size: *mut GLint, uniform_type: *mut GLenum, name: *mut c_char);
    GetActiveUniformBlockName(program: GLuint, index: GLuint, buf_size: GLsizei, length: *mut GLsizei, name: *mut c_char);
    GetActiveUniformBlockiv(program: GLuint, index: GLuint, pname: GLenum, params: *mut GLint);
    GetActiveUniformsiv(program: GLuint, count: GLsizei, indices: *const GLuint, pname: GLenum, params: *mut GLint);
    GetAttribLocation(program: GLuint, name: *const c_char) -> GLint;
    GetBooleanv(pname: GLenum, data: *mut GLboolean);
    GetBufferParameteriv(target: GLenum, pname: GLenum, params: *mut GLint);
    GetError() -> GLenum;
    GetFloatv(pname: GLenum, data: *mut GLfloat);
    GetFragDataLocation(program: GLuint, name: *const c_char) -> GLint;
    GetFramebufferAttachmentParameteriv(target: GLenum, attachment: GLenum, pname: GLenum, params: *mut GLint);
    GetInteger64v(pname: GLenum, data: *mut i64);
    GetIntegeri_v(target: GLenum, index: GLuint, data: *mut GLint);
    GetIntegerv(pname: GLenum, data: *mut GLint);
    GetInternalformativ(target: GLenum, internalformat: GLenum, pname: GLenum, buf_size: GLsizei, params: *mut GLint);
    GetProgramInfoLog(program: GLuint, buf_size: GLsizei, length: *mut GLsizei, log: *mut c_char);
    GetProgramiv(program: GLuint, pname: GLenum, params: *mut GLint);
    GetQueryObjectuiv(id: GLuint, pname: GLenum, params: *mut GLuint);
    GetQueryiv(target: GLenum, pname: GLenum, params: *mut GLint);
    GetRenderbufferParameteriv(target: GLenum, pname: GLenum, params: *mut GLint);
    GetSamplerParameterfv(sampler: GLuint, pname: GLenum, params: *mut GLfloat);
    GetSamplerParameteriv(sampler: GLuint, pname: GLenum, params: *mut GLint);
    GetShaderInfoLog(shader: GLuint, buf_size: GLsizei, length: *mut GLsizei, log: *mut c_char);
    GetShaderPrecisionFormat(shader_type: GLenum, precision_type: GLenum, range: *mut GLint, precision: *mut GLint);
    GetShaderiv(shader: GLuint, pname: GLenum, params: *mut GLint);
    GetString(name: GLenum) -> *const u8;
    GetStringi(name: GLenum, index: GLuint) -> *const u8;
    GetSynciv(sync: GLsync, pname: GLenum, buf_size: GLsizei, length: *mut GLsizei, values: *mut GLint);
    GetTexParameterfv(target: GLenum, pname: GLenum, params: *mut GLfloat);
    GetTexParameteriv(target: GLenum, pname: GLenum, params: *mut GLint);
    GetTransformFeedbackVarying(program: GLuint, index: GLuint, buf_size: GLsizei, length: *mut GLsizei, size: *mut GLsizei, var_type: *mut GLenum, name: *mut c_char);
    GetUniformBlockIndex(program: GLuint, name: *const c_char) -> GLuint;
    GetUniformIndices(program: GLuint, count: GLsizei, names: *const *const c_char, indices: *mut GLuint);
    GetUniformLocation(program: GLuint, name: *const c_char) -> GLint;
    GetUniformfv(program: GLuint, location: GLint, params: *mut GLfloat);
    GetUniformiv(program: GLuint, location: GLint, params: *mut GLint);
    GetUniformuiv(program: GLuint, location: GLint, params: *mut GLuint);
    GetVertexAttribPointerv(index: GLuint, pname: GLenum, pointer: *mut *mut c_void);
    GetVertexAttribfv(index: GLuint, pname: GLenum, params: *mut GLfloat);
    GetVertexAttribiv(index: GLuint, pname: GLenum, params: *mut GLint);
    Hint(target: GLenum, mode: GLenum);
    InvalidateFramebuffer(target: GLenum, count: GLsizei, attachments: *const GLenum);
    IsBuffer(buffer: GLuint) -> GLboolean;
    IsEnabled(cap: GLenum) -> GLboolean;
    IsFramebuffer(framebuffer: GLuint) -> GLboolean;
    IsProgram(program: GLuint) -> GLboolean;
    IsQuery(id: GLuint) -> GLboolean;
    IsRenderbuffer(renderbuffer: GLuint) -> GLboolean;
    IsSampler(sampler: GLuint) -> GLboolean;
    IsShader(shader: GLuint) -> GLboolean;
    IsSync(sync: GLsync) -> GLboolean;
    IsTexture(texture: GLuint) -> GLboolean;
    IsTransformFeedback(id: GLuint) -> GLboolean;
    IsVertexArray(array: GLuint) -> GLboolean;
    LineWidth(width: GLfloat);
    LinkProgram(program: GLuint);
    MapBufferRange(target: GLenum, offset: GLintptr, length: GLsizeiptr, access: GLuint) -> *mut c_void;
    PauseTransformFeedback();
    PixelStorei(pname: GLenum, param: GLint);
    PolygonOffset(factor: GLfloat, units: GLfloat);
    ReadBuffer(src: GLenum);
    ReadPixels(x: GLint, y: GLint, width: GLsizei, height: GLsizei, format: GLenum, pixel_type: GLenum, data: *mut c_void);
    RenderbufferStorage(target: GLenum, internalformat: GLenum, width: GLsizei, height: GLsizei);
    RenderbufferStorageMultisample(target: GLenum, samples: GLsizei, internalformat: GLenum, width: GLsizei, height: GLsizei);
    ResumeTransformFeedback();
    SampleCoverage(value: GLfloat, invert: GLboolean);
    SamplerParameterf(sampler: GLuint, pname: GLenum, param: GLfloat);
    SamplerParameteri(sampler: GLuint, pname: GLenum, param: GLint);
    Scissor(x: GLint, y: GLint, width: GLsizei, height: GLsizei);
    ShaderSource(shader: GLuint, count: GLsizei, strings: *const *const c_char, lengths: *const GLint);
    StencilFunc(func: GLenum, reference: GLint, mask: GLuint);
    StencilFuncSeparate(face: GLenum, func: GLenum, reference: GLint, mask: GLuint);
    StencilMask(mask: GLuint);
    StencilMaskSeparate(face: GLenum, mask: GLuint);
    StencilOp(fail: GLenum, zfail: GLenum, zpass: GLenum);
    StencilOpSeparate(face: GLenum, fail: GLenum, zfail: GLenum, zpass: GLenum);
    TexImage2D(target: GLenum, level: GLint, internalformat: GLint, width: GLsizei, height: GLsizei, border: GLint, format: GLenum, pixel_type: GLenum, data: *const c_void);
    TexImage3D(target: GLenum, level: GLint, internalformat: GLint, width: GLsizei, height: GLsizei, depth: GLsizei, border: GLint, format: GLenum, pixel_type: GLenum, data: *const c_void);
    TexParameterf(target: GLenum, pname: GLenum, param: GLfloat);
    TexParameteri(target: GLenum, pname: GLenum, param: GLint);
    TexStorage2D(target: GLenum, levels: GLsizei, internalformat: GLenum, width: GLsizei, height: GLsizei);
    TexStorage3D(target: GLenum, levels: GLsizei, internalformat: GLenum, width: GLsizei, height: GLsizei, depth: GLsizei);
    TexSubImage2D(target: GLenum, level: GLint, xoffset: GLint, yoffset: GLint, width: GLsizei, height: GLsizei, format: GLenum, pixel_type: GLenum, data: *const c_void);
    TexSubImage3D(target: GLenum, level: GLint, xoffset: GLint, yoffset: GLint, zoffset: GLint, width: GLsizei, height: GLsizei, depth: GLsizei, format: GLenum, pixel_type: GLenum, data: *const c_void);
    TransformFeedbackVaryings(program: GLuint, count: GLsizei, varyings: *const *const c_char, buffer_mode: GLenum);
    Uniform1f(location: GLint, x: GLfloat);
    Uniform1fv(location: GLint, count: GLsizei, value: *const GLfloat);
    Uniform1i(location: GLint, x: GLint);
    Uniform1iv(location: GLint, count: GLsizei, value: *const GLint);
    Uniform1ui(location: GLint, x: GLuint);
    Uniform1uiv(location: GLint, count: GLsizei, value: *const GLuint);
    Uniform2f(location: GLint, x: GLfloat, y: GLfloat);
    Uniform2fv(location: GLint, count: GLsizei, value: *const GLfloat);
    Uniform2i(location: GLint, x: GLint, y: GLint);
    Uniform2iv(location: GLint, count: GLsizei, value: *const GLint);
    Uniform2ui(location: GLint, x: GLuint, y: GLuint);
    Uniform2uiv(location: GLint, count: GLsizei, value: *const GLuint);
    Uniform3f(location: GLint, x: GLfloat, y: GLfloat, z: GLfloat);
    Uniform3fv(location: GLint, count: GLsizei, value: *const GLfloat);
    Uniform3i(location: GLint, x: GLint, y: GLint, z: GLint);
    Uniform3iv(location: GLint, count: GLsizei, value: *const GLint);
    Uniform3ui(location: GLint, x: GLuint, y: GLuint, z: GLuint);
    Uniform3uiv(location: GLint, count: GLsizei, value: *const GLuint);
    Uniform4f(location: GLint, x: GLfloat, y: GLfloat, z: GLfloat, w: GLfloat);
    Uniform4fv(location: GLint, count: GLsizei, value: *const GLfloat);
    Uniform4i(location: GLint, x: GLint, y: GLint, z: GLint, w: GLint);
    Uniform4iv(location: GLint, count: GLsizei, value: *const GLint);
    Uniform4ui(location: GLint, x: GLuint, y: GLuint, z: GLuint, w: GLuint);
    Uniform4uiv(location: GLint, count: GLsizei, value: *const GLuint);
    UniformBlockBinding(program: GLuint, index: GLuint, binding: GLuint);
    UniformMatrix2fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UniformMatrix2x3fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UniformMatrix2x4fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UniformMatrix3fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UniformMatrix3x2fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UniformMatrix3x4fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UniformMatrix4fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UniformMatrix4x2fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UniformMatrix4x3fv(location: GLint, count: GLsizei, transpose: GLboolean, value: *const GLfloat);
    UnmapBuffer(target: GLenum) -> GLboolean;
    UseProgram(program: GLuint);
    ValidateProgram(program: GLuint);
    VertexAttrib1f(index: GLuint, x: GLfloat);
    VertexAttrib1fv(index: GLuint, v: *const GLfloat);
    VertexAttrib2f(index: GLuint, x: GLfloat, y: GLfloat);
    VertexAttrib2fv(index: GLuint, v: *const GLfloat);
    VertexAttrib3f(index: GLuint, x: GLfloat, y: GLfloat, z: GLfloat);
    VertexAttrib3fv(index: GLuint, v: *const GLfloat);
    VertexAttrib4f(index: GLuint, x: GLfloat, y: GLfloat, z: GLfloat, w: GLfloat);
    VertexAttrib4fv(index: GLuint, v: *const GLfloat);
    VertexAttribDivisor(index: GLuint, divisor: GLuint);
    VertexAttribI4i(index: GLuint, x: GLint, y: GLint, z: GLint, w: GLint);
    VertexAttribI4iv(index: GLuint, v: *const GLint);
    VertexAttribI4ui(index: GLuint, x: GLuint, y: GLuint, z: GLuint, w: GLuint);
    VertexAttribI4uiv(index: GLuint, v: *const GLuint);
    VertexAttribIPointer(index: GLuint, size: GLint, attrib_type: GLenum, stride: GLsizei, pointer: *const c_void);
    VertexAttribPointer(index: GLuint, size: GLint, attrib_type: GLenum, normalized: GLboolean, stride: GLsizei, pointer: *const c_void);
    Viewport(x: GLint, y: GLint, width: GLsizei, height: GLsizei);
}

// Enum values used by the drawing-buffer code. Everything else a page passes
// through unchanged, so the binding does not need a full constant table.
pub const FRAMEBUFFER: GLenum = 0x8D40;
pub const READ_FRAMEBUFFER: GLenum = 0x8CA8;
pub const DRAW_FRAMEBUFFER: GLenum = 0x8CA9;
pub const RENDERBUFFER: GLenum = 0x8D41;
pub const COLOR_ATTACHMENT0: GLenum = 0x8CE0;
pub const DEPTH_STENCIL_ATTACHMENT: GLenum = 0x821A;
pub const DEPTH_ATTACHMENT: GLenum = 0x8D00;
pub const STENCIL_ATTACHMENT: GLenum = 0x8D20;
pub const FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;
pub const RGBA8: GLenum = 0x8058;
pub const DEPTH24_STENCIL8: GLenum = 0x88F0;
pub const DEPTH_COMPONENT16: GLenum = 0x81A5;
pub const STENCIL_INDEX8: GLenum = 0x8D48;
pub const COLOR_BUFFER_BIT: u32 = 0x4000;
pub const DEPTH_BUFFER_BIT: u32 = 0x0100;
pub const STENCIL_BUFFER_BIT: u32 = 0x0400;
pub const NEAREST: GLenum = 0x2600;
pub const RGBA: GLenum = 0x1908;
pub const UNSIGNED_BYTE: GLenum = 0x1401;
pub const SCISSOR_TEST: GLenum = 0x0C11;
pub const NO_ERROR: GLenum = 0;
pub const MAX_SAMPLES: GLenum = 0x8D57;
pub const VENDOR: GLenum = 0x1F00;
pub const RENDERER: GLenum = 0x1F01;
pub const VERSION: GLenum = 0x1F02;
pub const EXTENSIONS: GLenum = 0x1F03;
pub const NUM_EXTENSIONS: GLenum = 0x821D;
pub const SHADING_LANGUAGE_VERSION: GLenum = 0x8B8C;

/// Read a GL string such as `GL_RENDERER`. Returns an empty string on null.
///
/// # Safety
/// A GL context that owns `gl` must be current.
pub unsafe fn get_string(gl: &Gl, name: GLenum) -> String {
    let pointer = unsafe { (gl.GetString)(name) };
    if pointer.is_null() {
        return String::new();
    }
    // SAFETY: GL returns a NUL-terminated static string.
    unsafe { std::ffi::CStr::from_ptr(pointer.cast()) }
        .to_string_lossy()
        .into_owned()
}
