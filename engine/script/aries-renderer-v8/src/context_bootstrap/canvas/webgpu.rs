//! Glue between the WebGPU crate and Aries' canvas and navigator objects.
//!
//! `aries-webgpu` builds the script objects and talks to wgpu. This file gives
//! it the two things only the renderer knows: how big a canvas is, and how to
//! hand a finished frame to the page painter.

use std::rc::Rc;

use super::backing_store::{canvas_like_dimensions, html_canvas_identity};
use crate::context_bootstrap::{GpuFrame, GpuFrameSource};
use crate::util::{v8_string, v8str};

fn canvas_size<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    canvas: v8::Local<'s, v8::Object>,
) -> Option<(u32, u32)> {
    canvas_like_dimensions(scope, canvas)
}

/// Register a WebGPU canvas with the host: the host asks `source` for a new
/// frame whenever it paints, and `notifier` tells it that one is waiting.
fn attach_canvas<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    canvas: v8::Local<'s, v8::Object>,
    source: aries_webgpu::FrameSource,
) -> Option<aries_webgpu::DirtyNotifier> {
    // OffscreenCanvas has no element in the page, so nothing paints it.
    let (host, handle) = html_canvas_identity(scope, canvas)?;
    let frames: GpuFrameSource = Rc::new(move || {
        source().map(|frame| GpuFrame {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
        })
    });
    // SAFETY: the host pointer comes from the canvas wrapper's own runtime and
    // is only used on its owner thread.
    unsafe { &mut *host }.set_canvas_gpu_source(handle, frames);
    Some(Rc::new(move || {
        // SAFETY: as above; the notifier runs on the same thread.
        unsafe { &mut *host }.mark_canvas_gpu_dirty(handle);
    }))
}

/// Register the zero-copy GPU layer of a WebGPU canvas with the host.
fn attach_layer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    canvas: v8::Local<'s, v8::Object>,
    presenter: aries_gpu_layer::LayerPresenter,
) {
    if let Some((host, handle)) = html_canvas_identity(scope, canvas) {
        // SAFETY: the host pointer comes from the canvas wrapper's own runtime
        // and is only used on its owner thread.
        unsafe { &mut *host }.set_canvas_gpu_layer(handle, false, presenter);
    }
}

fn ensure_hooks() {
    aries_webgpu::set_host_hooks(aries_webgpu::HostHooks { canvas_size, attach_canvas });
    aries_webgpu::set_layer_hooks(aries_webgpu::LayerHooks { attach_layer });
}

/// `canvas.getContext('webgpu')`.
pub(crate) fn build_webgpu_context_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<v8::Local<'s, v8::Object>> {
    ensure_hooks();
    aries_webgpu::create_canvas_context(scope)
}

fn navigator_gpu_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) {
    ensure_hooks();
    match aries_webgpu::navigator_gpu(scope) {
        Some(gpu) => rv.set(gpu),
        None => rv.set_undefined(),
    }
}

/// Add `navigator.gpu` to the Navigator interface.
pub(super) fn install_template_bindings<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    template: v8::Local<'s, v8::FunctionTemplate>,
    name: &str,
) {
    if name != "Navigator" {
        return;
    }
    let prototype = template.prototype_template(scope);
    let getter = v8::FunctionTemplate::builder(navigator_gpu_getter)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    if let Some(class_name) = v8_string(scope, "get gpu") {
        getter.set_class_name(class_name);
    }
    prototype.set_accessor_property(
        v8str(scope, "gpu").into(),
        Some(getter),
        None,
        v8::PropertyAttribute::NONE,
    );
}
