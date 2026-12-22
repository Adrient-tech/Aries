//! Headless OpenGL ES context and WebGL drawing buffer for Aries.
//!
//! Aries implements WebGL 1 and 2 by running the page's GL calls on a real
//! OpenGL ES 3.0 context created through EGL without any window. WebGL maps
//! almost one to one onto GLES, which keeps GLSL ES shaders, extensions and
//! texture formats working exactly as the driver defines them.
//!
//! This crate owns only the GL side: the function table (`gl`), the EGL
//! context and the page-visible drawing buffer (`context`). The V8 binding that
//! turns JavaScript calls into GL calls lives in `aries-renderer-v8`.

mod context;
mod egl;
pub mod gl;
pub mod probe;
pub mod video;

pub use context::{ContextAttributes, FrameSize, GlContext};
