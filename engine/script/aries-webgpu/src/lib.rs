//! WebGPU for Aries, implemented on wgpu.
//!
//! `navigator.gpu` and the `GPU*` interfaces are created at run time from a
//! class table (`classes`), so the embedder only has to:
//! 1. call `set_host_hooks` once (canvas size and frame delivery),
//! 2. call `install` (defines the `GPU*` globals) and `navigator_gpu` (the
//!    object behind `navigator.gpu`),
//! 3. call `create_canvas_context` for `canvas.getContext('webgpu')`.
//!
//! The binding design follows Deno's `deno_webgpu` (MIT, https://github.com/denoland/deno):
//! script objects hold an id, native objects live in a table, descriptors are
//! read member by member. The code here is written for Aries' V8 layer and
//! wgpu 29 rather than copied; see `THIRD_PARTY_NOTICES.md` for the credit.

mod adapter;
mod canvas;
mod classes;
mod convert;
mod ctx;
mod encoders;
mod layer_pass;
mod pipelines;
mod resources;
mod store;

pub use canvas::{
    DirtyNotifier, Frame, FrameSource, HostHooks, LayerHooks, create_canvas_context, set_host_hooks,
    set_layer_hooks,
};
pub use classes::{install, navigator_gpu};
