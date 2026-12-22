//! Child-process check of the zero-copy path (see `aries_gpu_layer::probe`).
//!
//! Runs the real production path on a 64x64 canvas: Vulkan device, UUID match
//! with the GL driver, dmabuf allocation, EGL import, GL render, native fence,
//! then reads the shared image back through Vulkan and compares the pixels.
//! `Ok(())` means the path works on this machine; every failure is an `Err`
//! that the caller turns into a non-zero exit. A driver abort ends the
//! process too, which the parent also counts as a failure.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use aries_gpu_layer::{LayerPresent, LayerSlot, SharedGpu};

use crate::context::{ContextAttributes, GlContext, RING_LEN};

const SIZE: u32 = 64;

pub fn run() -> Result<(), String> {
    if !aries_gpu_layer::interop_enabled() {
        return Err("probe started without ARIES_GPU_LAYERS=1".to_owned());
    }
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .map_err(|error| format!("no Vulkan adapter: {error:?}"))?;
    if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
        return Err("the Vulkan adapter is a software renderer".to_owned());
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("aries gpu probe"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        trace: wgpu::Trace::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
    }))
    .map_err(|error| format!("Vulkan device creation failed: {error:?}"))?;
    let device = Arc::new(device);
    let queue = Arc::new(queue);
    aries_gpu_layer::set_shared_gpu(Some(SharedGpu { device: device.clone(), queue: queue.clone() }));

    let attributes = ContextAttributes {
        alpha: true,
        depth: false,
        stencil: false,
        antialias: false,
        premultiplied_alpha: true,
        preserve_drawing_buffer: false,
    };
    let mut context = GlContext::new(attributes, false, SIZE, SIZE)?;
    if !context.make_current() {
        return Err("eglMakeCurrent failed".to_owned());
    }
    let slot = LayerSlot::new(Arc::new(|| {}), false);

    // Two laps over the ring. wgpu may zero-initialise a texture the first
    // time it reads it, which can hide the GL write of that first use, so only
    // the second use of each buffer is judged.
    let colors: [[f32; 4]; 3] = [[0.2, 0.4, 0.6, 1.0], [0.8, 0.2, 0.1, 1.0], [0.1, 0.7, 0.3, 1.0]];
    let frames = RING_LEN * 2 + 1;
    for index in 0..frames {
        let color = colors[index % colors.len()];
        context.fill_for_probe(color);
        let mut presented = LayerPresent::Busy;
        for _ in 0..50 {
            presented = context.present_to_slot(&slot);
            if presented != LayerPresent::Busy {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if presented != LayerPresent::New {
            return Err(format!("frame {index}: present gave {presented:?}"));
        }
        let frame = wait_for_frame(&slot)?;
        let pixels = read_texture(&device, &queue, frame.texture())?;
        if index >= RING_LEN {
            let expected = color.map(|channel| (channel * 255.0).round() as i32);
            for (position, pixel) in pixels.chunks_exact(4).enumerate() {
                let ok = pixel.iter().zip(expected).all(|(got, want)| (i32::from(*got) - want).abs() <= 2);
                if !ok {
                    return Err(format!(
                        "frame {index}: pixel {position} is {pixel:?}, expected {expected:?}"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The newest frame whose fence has signalled, within two seconds.
fn wait_for_frame(slot: &LayerSlot) -> Result<Arc<aries_gpu_layer::LayerFrame>, String> {
    let started = Instant::now();
    loop {
        let acquired = slot.acquire();
        if let Some(frame) = acquired.frame
            && !acquired.waiting
        {
            return Ok(frame);
        }
        if started.elapsed() > Duration::from_secs(2) {
            return Err("the GL fence never signalled".to_owned());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// RGBA8 contents of a `SIZE` x `SIZE` texture, rows tightly packed.
fn read_texture(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Result<Vec<u8>, String> {
    let row_bytes = SIZE * 4;
    let padded = row_bytes.next_multiple_of(256);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("aries gpu probe readback"),
        size: u64::from(padded) * u64::from(SIZE),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: None },
        },
        wgpu::Extent3d { width: SIZE, height: SIZE, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);
    let (sender, receiver) = mpsc::channel();
    buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|error| format!("GPU poll failed: {error:?}"))?;
    receiver
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "GPU read-back timed out".to_owned())?
        .map_err(|error| format!("GPU read-back failed: {error:?}"))?;
    let data = buffer.slice(..).get_mapped_range();
    let mut pixels = Vec::with_capacity((row_bytes * SIZE) as usize);
    for row in 0..SIZE as usize {
        let start = row * padded as usize;
        pixels.extend_from_slice(&data[start..start + row_bytes as usize]);
    }
    drop(data);
    buffer.unmap();
    Ok(pixels)
}
