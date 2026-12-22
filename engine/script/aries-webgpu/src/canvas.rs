//! `GPUCanvasContext`: a canvas that shows what WebGPU renders.
//!
//! `getCurrentTexture()` hands out a texture owned by this crate. When the
//! page submits work after taking it, the canvas is marked drawn and the host
//! pulls the picture the next time it paints: the texture is copied into a
//! staging buffer and read back as straight-alpha RGBA8.
//!
//! Zero-copy path: when the page's device is the window renderer's device
//! (`DeviceEntry::shared`), `present_layer` runs a GPU pass from the page's
//! texture into a ring texture and publishes it to the canvas's layer slot; the
//! window draws it. `read_frame` stays for on-demand pixels and for devices
//! that are not shared.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
};

use aries_gpu_layer::{LayerFrame, LayerImage, LayerPresent, LayerPresenter, LayerSlot};

use crate::{
    adapter::DeviceEntry,
    convert::{parse_texture_format, texture_format_name},
    ctx::{Ctx, Out, prop_enum, prop_string, prop_u32, set_string},
    resources::wrap_texture,
};

/// A finished frame: top-down, straight-alpha RGBA8.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Called by the host when it paints; returns `Some` only after new drawing.
pub type FrameSource = Rc<dyn Fn() -> Option<Frame>>;

/// Tells the host that the canvas changed and needs repainting.
pub type DirtyNotifier = Rc<dyn Fn()>;

/// What this crate needs from the embedder.
#[derive(Clone, Copy)]
pub struct HostHooks {
    /// Current size of the canvas element in pixels.
    pub canvas_size: for<'s> fn(&mut v8::PinScope<'s, '_>, v8::Local<'s, v8::Object>) -> Option<(u32, u32)>,
    /// Register `source` as the picture of `canvas`; returns the repaint notifier.
    pub attach_canvas:
        for<'s> fn(&mut v8::PinScope<'s, '_>, v8::Local<'s, v8::Object>, FrameSource) -> Option<DirtyNotifier>,
}

/// Optional zero-copy hook: the embedder registers a GPU layer for the canvas.
/// The presenter publishes the newest drawing to the slot it is called with.
#[derive(Clone, Copy)]
pub struct LayerHooks {
    pub attach_layer:
        for<'s> fn(&mut v8::PinScope<'s, '_>, v8::Local<'s, v8::Object>, LayerPresenter),
}

thread_local! {
    static HOOKS: Cell<Option<HostHooks>> = const { Cell::new(None) };
    static LAYER_HOOKS: Cell<Option<LayerHooks>> = const { Cell::new(None) };
}

pub fn set_host_hooks(hooks: HostHooks) {
    HOOKS.with(|slot| slot.set(Some(hooks)));
}

/// Turn on the zero-copy path (see `LayerHooks`). Without it every frame is
/// read back as before.
pub fn set_layer_hooks(hooks: LayerHooks) {
    LAYER_HOOKS.with(|slot| slot.set(Some(hooks)));
}

/// Slot the embedder stores the owning canvas under (see
/// `attach_canvas_like_context_object` in aries-renderer-v8).
const CANVAS_OWNER_SLOT: &str = "__ariesCanvasOwner";

struct Config {
    device: Rc<DeviceEntry>,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    premultiplied: bool,
}

#[derive(Default)]
struct State {
    config: Option<Config>,
    current: Option<wgpu::Texture>,
    drawn: bool,
    notified: bool,
    notifier: Option<DirtyNotifier>,
    attached: bool,
    layer_attached: bool,
    /// Presented-frame textures. A texture is free when its lease is the only
    /// reference (the window dropped every frame that used it).
    ring: Vec<RingTexture>,
}

struct RingTexture {
    texture: wgpu::Texture,
    lease: Arc<()>,
}

pub(crate) struct CanvasEntry {
    state: RefCell<State>,
}

impl CanvasEntry {
    pub(crate) fn new() -> Self {
        Self { state: RefCell::new(State::default()) }
    }

    /// The page submitted work: if it holds this frame's texture, the canvas
    /// has new content.
    pub(crate) fn note_submit(&self) {
        let notifier = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            if state.current.is_none() {
                return;
            }
            state.drawn = true;
            if state.notified {
                return;
            }
            state.notified = true;
            state.notifier.clone()
        };
        if let Some(notifier) = notifier {
            notifier();
        }
    }

    /// Zero-copy present: run the layer pass from the page's texture into a
    /// free ring texture and publish it to `slot`. No CPU copy.
    pub(crate) fn present_layer(&self, slot: &LayerSlot) -> LayerPresent {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return LayerPresent::Busy;
        };
        let Some(config) = state.config.as_ref() else {
            return LayerPresent::Unchanged;
        };
        if !config.device.shared {
            return LayerPresent::Unavailable;
        }
        let device = config.device.clone();
        let opaque = !config.premultiplied;
        if !state.drawn {
            return LayerPresent::Unchanged;
        }
        let Some(source) = state.current.clone() else {
            return LayerPresent::Unchanged;
        };
        let (width, height) = (source.width(), source.height());
        state.ring.retain(|entry| entry.texture.width() == width && entry.texture.height() == height);
        let free = state.ring.iter().position(|entry| Arc::strong_count(&entry.lease) == 1);
        let index = match free {
            Some(index) => index,
            None if state.ring.len() < 4 => {
                let texture = device.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("aries canvas layer"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: crate::layer_pass::OUTPUT_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                state.ring.push(RingTexture { texture, lease: Arc::new(()) });
                state.ring.len() - 1
            }
            None => return LayerPresent::Busy,
        };
        let output = state.ring[index].texture.clone();
        let lease = state.ring[index].lease.clone();
        {
            let mut pass = device.layer_pass.borrow_mut();
            let pass = pass.get_or_insert_with(|| crate::layer_pass::LayerPass::new(&device.device));
            pass.run(&device.device, &device.queue, &source, &output, opaque);
        }
        slot.publish(LayerFrame {
            image: LayerImage::Texture(output),
            width,
            height,
            fence: None,
            keep_alive: Some(lease),
            serial: 0,
        });
        state.drawn = false;
        state.notified = false;
        LayerPresent::New
    }

    /// Read the finished frame back, if the page drew since the last call.
    fn take_frame(&self) -> Option<Frame> {
        let mut state = self.state.try_borrow_mut().ok()?;
        // A canvas shown through a GPU layer presented its drawing already
        // (`drawn` is false) but the page texture still holds the picture, so
        // an on-demand read (screenshot, drawImage) can take it from there.
        let layered = state.layer_attached && state.current.is_some();
        if !state.drawn && !layered {
            return None;
        }
        let texture = if layered { state.current.clone()? } else { state.current.take()? };
        let config = state.config.as_ref()?;
        let frame = read_frame(&config.device, &texture, config.format, config.premultiplied);
        state.drawn = false;
        state.notified = false;
        frame
    }
}

fn hooks() -> Option<HostHooks> {
    HOOKS.with(Cell::get)
}

fn owner_canvas<'s>(c: &mut Ctx<'_, 's, '_>) -> Option<v8::Local<'s, v8::Object>> {
    aries_v8_util::get_private_object(c.scope, c.this, CANVAS_OWNER_SLOT)
}

pub(crate) fn context_configure<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(entry) = c.entry::<CanvasEntry>() else {
        return Out::Fail;
    };
    let Ok(Some(descriptor)) = c.dictionary(0) else {
        return c.throw_type("configure() expects a GPUCanvasConfiguration.");
    };
    let Some(device_value) = crate::ctx::prop(c.scope, descriptor, "device") else {
        return c.throw_type("GPUCanvasConfiguration.device is required.");
    };
    // Resolve the device through the same wrapper type `arg_device` uses.
    let device = {
        let found = crate::ctx::entry_of::<crate::adapter::DeviceHandle>(c.scope, device_value);
        match found {
            Some(handle) => handle.0.clone(),
            None => return c.throw_type("GPUCanvasConfiguration.device is not a GPUDevice."),
        }
    };
    let Ok(Some(format)) = prop_enum(c.scope, descriptor, "format", parse_texture_format, "GPUTextureFormat") else {
        return c.throw_type("GPUCanvasConfiguration.format is required.");
    };
    if !matches!(
        format,
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba16Float
    ) {
        return c.throw_type(&format!(
            "'{}' is not a supported canvas format; use rgba8unorm, bgra8unorm or rgba16float.",
            texture_format_name(format)
        ));
    }
    let usage = prop_u32(c.scope, descriptor, "usage").unwrap_or(wgpu::TextureUsages::RENDER_ATTACHMENT.bits());
    let premultiplied = prop_string(c.scope, descriptor, "alphaMode").as_deref() == Some("premultiplied");
    let Some(canvas) = owner_canvas(c) else {
        return c.throw_type("The context is not attached to a canvas.");
    };
    {
        let mut state = entry.state.borrow_mut();
        state.config = Some(Config {
            device: device.clone(),
            format,
            usage: wgpu::TextureUsages::from_bits_truncate(usage),
            premultiplied,
        });
        state.current = None;
        state.drawn = false;
    }
    device.canvases.borrow_mut().push(Rc::downgrade(&entry));
    let attached = entry.state.borrow().attached;
    if !attached && let Some(hooks) = hooks() {
        let source_entry = entry.clone();
        let source: FrameSource = Rc::new(move || source_entry.take_frame());
        let notifier = (hooks.attach_canvas)(c.scope, canvas, source);
        let mut state = entry.state.borrow_mut();
        state.notifier = notifier;
        state.attached = true;
    }
    // Zero-copy layer: only for a canvas on the window's own device.
    let layer_attached = entry.state.borrow().layer_attached;
    if !layer_attached
        && device.shared
        && aries_gpu_layer::enabled()
        && let Some(layer_hooks) = LAYER_HOOKS.with(Cell::get)
    {
        let presenter_entry = entry.clone();
        let presenter: LayerPresenter = Rc::new(move |slot: &LayerSlot| presenter_entry.present_layer(slot));
        (layer_hooks.attach_layer)(c.scope, canvas, presenter);
        entry.state.borrow_mut().layer_attached = true;
    }
    Out::Undefined
}

pub(crate) fn context_unconfigure<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(entry) = c.entry::<CanvasEntry>() else {
        return Out::Fail;
    };
    let mut state = entry.state.borrow_mut();
    state.config = None;
    state.current = None;
    state.drawn = false;
    Out::Undefined
}

pub(crate) fn context_get_current_texture<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(entry) = c.entry::<CanvasEntry>() else {
        return Out::Fail;
    };
    let Some(canvas) = owner_canvas(c) else {
        return c.throw_type("The context is not attached to a canvas.");
    };
    let (width, height) = match hooks() {
        Some(hooks) => (hooks.canvas_size)(c.scope, canvas).unwrap_or((300, 150)),
        None => (300, 150),
    };
    let (width, height) = (width.max(1), height.max(1));
    let (device, texture) = {
        let mut state = entry.state.borrow_mut();
        let Some(config) = state.config.as_ref() else {
            drop(state);
            aries_v8_util::throw_dom_exception(
                c.scope,
                "InvalidStateError",
                "The canvas context is not configured.",
            );
            return Out::Fail;
        };
        let device = config.device.clone();
        let reuse = state
            .current
            .as_ref()
            .filter(|texture| texture.width() == width && texture.height() == height)
            .cloned();
        let texture = match reuse {
            Some(texture) => texture,
            None => {
                // A new frame starts from a cleared texture.
                let config = state.config.as_ref().expect("checked above");
                let texture = device.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("canvas"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: config.format,
                    usage: config.usage | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                state.current = Some(texture.clone());
                state.drawn = false;
                texture
            }
        };
        (device, texture)
    };
    match wrap_texture(c, texture, device, None) {
        Some(object) => Out::Value(object.into()),
        None => Out::Fail,
    }
}

pub(crate) fn context_get_configuration<'s>(c: &mut Ctx<'_, 's, '_>) -> Out<'s> {
    let Some(entry) = c.entry::<CanvasEntry>() else {
        return Out::Fail;
    };
    let state = entry.state.borrow();
    let Some(config) = state.config.as_ref() else {
        return Out::Value(v8::null(c.scope).into());
    };
    let (format, usage, alpha) = (
        texture_format_name(config.format),
        config.usage.bits(),
        if config.premultiplied { "premultiplied" } else { "opaque" },
    );
    drop(state);
    let object = v8::Object::new(c.scope);
    set_string(c.scope, object, "format", format);
    crate::ctx::set_number(c.scope, object, "usage", f64::from(usage));
    set_string(c.scope, object, "alphaMode", alpha);
    Out::Value(object.into())
}

/// Create a `GPUCanvasContext` script object (for `canvas.getContext('webgpu')`).
pub fn create_canvas_context<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<v8::Local<'s, v8::Object>> {
    crate::classes::ensure_installed(scope);
    crate::ctx::wrap(scope, "GPUCanvasContext", None, CanvasEntry::new())
}

// --- Read-back ---------------------------------------------------------------

/// Half-precision float to f32.
fn half_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0f32 } else { 1.0 };
    let exponent = i32::from((bits >> 10) & 0x1F);
    let fraction = f32::from(bits & 0x03FF);
    match exponent {
        0 => sign * fraction * 2f32.powi(-24),
        31 => {
            if fraction == 0.0 { sign * f32::INFINITY } else { f32::NAN }
        }
        _ => sign * (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15),
    }
}

fn to_unorm8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn read_frame(
    device: &DeviceEntry,
    texture: &wgpu::Texture,
    format: wgpu::TextureFormat,
    premultiplied: bool,
) -> Option<Frame> {
    let (width, height) = (texture.width(), texture.height());
    let bytes_per_pixel = if format == wgpu::TextureFormat::Rgba16Float { 8 } else { 4 };
    let row_bytes = width * bytes_per_pixel;
    let padded_row_bytes = row_bytes.div_ceil(256) * 256;
    let staging = device.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("canvas read-back"),
        size: u64::from(padded_row_bytes) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("canvas read-back") });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_row_bytes),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    device.queue.submit([encoder.finish()]);
    let mapped = Arc::new(Mutex::new(false));
    let flag = mapped.clone();
    staging.slice(..).map_async(wgpu::MapMode::Read, move |result| {
        if let Ok(mut flag) = flag.lock() {
            *flag = result.is_ok();
        }
    });
    device.wait_idle();
    if !mapped.lock().map(|flag| *flag).unwrap_or(false) {
        return None;
    }
    let view = staging.slice(..).get_mapped_range();
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row in 0..height as usize {
        let start = row * padded_row_bytes as usize;
        let line = &view[start..start + row_bytes as usize];
        match format {
            wgpu::TextureFormat::Bgra8Unorm => {
                for pixel in line.chunks_exact(4) {
                    rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
                }
            }
            wgpu::TextureFormat::Rgba16Float => {
                for pixel in line.chunks_exact(8) {
                    for channel in pixel.chunks_exact(2) {
                        rgba.push(to_unorm8(half_to_f32(u16::from_le_bytes([channel[0], channel[1]]))));
                    }
                }
            }
            _ => rgba.extend_from_slice(line),
        }
    }
    drop(view);
    staging.unmap();
    if premultiplied {
        for pixel in rgba.chunks_exact_mut(4) {
            let alpha = u32::from(pixel[3]);
            if alpha != 0 && alpha != 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
    } else {
        // An opaque canvas ignores the alpha the page wrote.
        for pixel in rgba.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    Some(Frame { width, height, rgba })
}
