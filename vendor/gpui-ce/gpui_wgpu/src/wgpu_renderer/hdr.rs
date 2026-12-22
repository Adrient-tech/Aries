//! Aries: HDR output.
//!
//! When the platform asks for an HDR swapchain the whole scene is still drawn by the
//! ordinary pipelines, but into an intermediate `Rgba16Float` texture instead of the
//! swapchain. Values in that texture are *extended sRGB encoded*: the usual sRGB curve,
//! applied sign-preserving so values above 1.0 survive. SDR content therefore keeps the exact
//! numbers it had on an 8-bit target (blending included). One final pass decodes the texture
//! and writes it to the swapchain:
//!
//! * [`HdrOutputMode::ScRgb`]: `Rgba16Float` swapchain, linear light, sRGB primaries, 1.0 = 80 nits
//!   (the Wayland `windows_scrgb` image description). SDR white is placed at
//!   `reference_white_nits / 80`.
//! * [`HdrOutputMode::Pq`]: `Rgb10a2Unorm` swapchain, SMPTE ST 2084 (PQ), BT.2020 primaries.
//!   SDR white is placed at `reference_white_nits`.
//!
//! HDR video tiles are [`HdrTile`]-wrapped `Rgba16Float` textures holding premultiplied *linear* light where 1.0 is
//! SDR reference white and values above 1.0 are highlights. They are drawn by their own
//! pipeline straight into the intermediate (extended sRGB encode only, no tone mapping), so
//! the final pass reproduces them unchanged and anything painted over them still blends.

use std::num::NonZeroU64;

/// Which HDR encoding the swapchain carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HdrOutputMode {
    /// `Rgba16Float`, linear, sRGB primaries, 1.0 = 80 nits.
    ScRgb,
    /// `Rgb10a2Unorm`, PQ transfer, BT.2020 primaries.
    Pq,
}

impl HdrOutputMode {
    /// The swapchain texture format this mode presents with.
    pub fn swapchain_format(self) -> wgpu::TextureFormat {
        match self {
            HdrOutputMode::ScRgb => wgpu::TextureFormat::Rgba16Float,
            HdrOutputMode::Pq => wgpu::TextureFormat::Rgb10a2Unorm,
        }
    }
}

/// An HDR output request: the encoding and where SDR white sits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrOutput {
    pub mode: HdrOutputMode,
    /// Luminance of SDR reference white in cd/m2 (203 for ITU-R BT.2408).
    pub reference_white_nits: f32,
}

/// Marks a texture handed to GPUI as `SurfaceSource::Texture` as an HDR video tile: premultiplied
/// linear light in `Rgba16Float`, 1.0 = SDR reference white, values above 1.0 are highlights.
/// Wrap it as `Arc::new(HdrTile(texture))`. Other textures keep drawing exactly as before.
#[derive(Clone)]
pub struct HdrTile(pub wgpu::Texture);

/// The format of the scene texture and of every scene pipeline while HDR output is active.
pub(super) const HDR_SCENE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

const COMMON_WGSL: &str = r#"
fn srgb_oetf1(x: f32) -> f32 {
    let a = abs(x);
    var e: f32;
    if a <= 0.0031308 { e = a * 12.92; } else { e = 1.055 * pow(a, 1.0 / 2.4) - 0.055; }
    return select(e, -e, x < 0.0);
}
fn srgb_eotf1(x: f32) -> f32 {
    let a = abs(x);
    var l: f32;
    if a <= 0.04045 { l = a / 12.92; } else { l = pow((a + 0.055) / 1.055, 2.4); }
    return select(l, -l, x < 0.0);
}
fn srgb_oetf(v: vec3<f32>) -> vec3<f32> { return vec3<f32>(srgb_oetf1(v.x), srgb_oetf1(v.y), srgb_oetf1(v.z)); }
fn srgb_eotf(v: vec3<f32>) -> vec3<f32> { return vec3<f32>(srgb_eotf1(v.x), srgb_eotf1(v.y), srgb_eotf1(v.z)); }
"#;

const TILE_WGSL: &str = r#"
struct Tile {
    bounds: vec4<f32>,
    viewport: vec2<f32>,
    opacity: f32,
    pad: f32,
};
@group(3) @binding(0) var<uniform> tile: Tile;
@group(3) @binding(1) var source: texture_2d<f32>;
@group(3) @binding(2) var source_sampler: sampler;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vertex_main(@builtin(vertex_index) index: u32) -> VertexOut {
    let corner = vec2<f32>(f32(index & 1u), f32((index >> 1u) & 1u));
    let p = tile.bounds.xy + corner * tile.bounds.zw;
    var out: VertexOut;
    out.position = vec4<f32>(p.x / tile.viewport.x * 2.0 - 1.0, 1.0 - p.y / tile.viewport.y * 2.0, 0.0, 1.0);
    out.uv = corner;
    return out;
}

@fragment
fn fragment_main(in: VertexOut) -> @location(0) vec4<f32> {
    let c = textureSample(source, source_sampler, in.uv);
    var rgb = vec3<f32>(0.0);
    if c.a > 0.0 { rgb = c.rgb / c.a; }
    let encoded = srgb_oetf(rgb) * c.a;
    return vec4<f32>(encoded, c.a) * tile.opacity;
}
"#;

const PRESENT_WGSL: &str = r#"
struct Present {
    mode: u32,
    reference_white_nits: f32,
    pad0: f32,
    pad1: f32,
};
@group(0) @binding(0) var<uniform> present: Present;
@group(0) @binding(1) var scene: texture_2d<f32>;

@vertex
fn vertex_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

fn to_bt2020(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(vec3<f32>(0.6274039, 0.3292830, 0.0433131), c),
        dot(vec3<f32>(0.0690973, 0.9195404, 0.0113623), c),
        dot(vec3<f32>(0.0163914, 0.0880133, 0.8955953), c),
    );
}

fn pq_oetf(nits: vec3<f32>) -> vec3<f32> {
    let m1 = 0.1593017578125;
    let m2 = 78.84375;
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let y = pow(clamp(nits / 10000.0, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(m1));
    return pow((c1 + c2 * y) / (1.0 + c3 * y), vec3<f32>(m2));
}

@fragment
fn fragment_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(scene, vec2<i32>(position.xy), 0);
    var rgb = vec3<f32>(0.0);
    if c.a > 0.0 { rgb = c.rgb / c.a; }
    // Light relative to SDR reference white (1.0), signed.
    let linear = srgb_eotf(rgb);
    if present.mode == 0u {
        // scRGB: 1.0 = 80 nits.
        return vec4<f32>(linear * (present.reference_white_nits / 80.0) * c.a, c.a);
    }
    let nits = max(to_bt2020(linear), vec3<f32>(0.0)) * present.reference_white_nits;
    return vec4<f32>(pq_oetf(nits) * c.a, c.a);
}
"#;

fn module(device: &wgpu::Device, label: &str, body: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(format!("{COMMON_WGSL}\n{body}").into()),
    })
}

fn uniform_entry(binding: u32, visibility: wgpu::ShaderStages, size: u64) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(size),
        },
        count: None,
    }
}

fn texture_entry(binding: u32, visibility: wgpu::ShaderStages, filterable: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

/// Draws one `Rgba16Float` HDR tile into the scene texture.
pub(super) struct TilePipeline {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TileUniforms {
    bounds: [f32; 4],
    viewport: [f32; 2],
    opacity: f32,
    pad: f32,
}

impl TilePipeline {
    pub(super) fn new(device: &wgpu::Device, scene_format: wgpu::TextureFormat) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("aries hdr tile layout"),
            entries: &[
                uniform_entry(
                    0,
                    wgpu::ShaderStages::VERTEX_FRAGMENT,
                    std::mem::size_of::<TileUniforms>() as u64,
                ),
                texture_entry(1, wgpu::ShaderStages::FRAGMENT, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("aries hdr tile pipeline layout"),
            // Group 3 so the globals and data groups the scene pipelines bound stay valid.
            bind_group_layouts: &[None, None, None, Some(&layout)],
            immediate_size: 0,
        });
        let shader = module(device, "aries hdr tile", TILE_WGSL);
        let premultiplied = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("aries hdr tile"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: scene_format,
                    blend: Some(wgpu::BlendState {
                        color: premultiplied,
                        alpha: premultiplied,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("aries hdr tile sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            layout,
            pipeline,
            sampler,
        }
    }

    /// Draws `texture` over `bounds` (device pixels: x, y, width, height), limited to `mask`
    /// (same space). `viewport` is the target size in pixels.
    pub(super) fn draw(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'_>,
        texture: &wgpu::Texture,
        bounds: [f32; 4],
        mask: [f32; 4],
        viewport: (u32, u32),
    ) {
        let x0 = mask[0].max(bounds[0]).max(0.0).floor();
        let y0 = mask[1].max(bounds[1]).max(0.0).floor();
        let x1 = (mask[0] + mask[2]).min(bounds[0] + bounds[2]).min(viewport.0 as f32).ceil();
        let y1 = (mask[1] + mask[3]).min(bounds[1] + bounds[3]).min(viewport.1 as f32).ceil();
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let uniforms = TileUniforms {
            bounds,
            viewport: [viewport.0 as f32, viewport.1 as f32],
            opacity: 1.0,
            pad: 0.0,
        };
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("aries hdr tile uniforms"),
            size: std::mem::size_of::<TileUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let words: [f32; 8] = [
            uniforms.bounds[0],
            uniforms.bounds[1],
            uniforms.bounds[2],
            uniforms.bounds[3],
            uniforms.viewport[0],
            uniforms.viewport[1],
            uniforms.opacity,
            uniforms.pad,
        ];
        let mut bytes = [0u8; 32];
        for (chunk, word) in bytes.chunks_exact_mut(4).zip(words) {
            chunk.copy_from_slice(&word.to_ne_bytes());
        }
        queue.write_buffer(&buffer, 0, &bytes);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("aries hdr tile bind group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        pass.set_scissor_rect(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(3, &bind_group, &[]);
        pass.draw(0..4, 0..1);
        // The scene's own passes expect the full target to be drawable.
        pass.set_scissor_rect(0, 0, viewport.0, viewport.1);
    }
}

/// The final pass: scene texture to swapchain.
pub(super) struct PresentPipeline {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    scene: Option<SceneTexture>,
}

struct SceneTexture {
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
}

impl PresentPipeline {
    pub(super) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        output: HdrOutput,
    ) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("aries hdr present layout"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::FRAGMENT, 16),
                texture_entry(1, wgpu::ShaderStages::FRAGMENT, false),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("aries hdr present pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = module(device, "aries hdr present", PRESENT_WGSL);
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("aries hdr present"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vertex_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fragment_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: output.mode.swapchain_format(),
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("aries hdr present uniforms"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mode = match output.mode {
            HdrOutputMode::ScRgb => 0u32,
            HdrOutputMode::Pq => 1u32,
        };
        let mut bytes = [0u8; 16];
        bytes[0..4].copy_from_slice(&mode.to_ne_bytes());
        bytes[4..8].copy_from_slice(&output.reference_white_nits.to_ne_bytes());
        queue.write_buffer(&uniforms, 0, &bytes);
        Self {
            layout,
            pipeline,
            uniforms,
            scene: None,
        }
    }

    /// The texture the scene is drawn into this frame, sized `width` x `height`.
    pub(super) fn scene_view(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> wgpu::TextureView {
        let stale = self
            .scene
            .as_ref()
            .is_none_or(|scene| scene.width != width || scene.height != height);
        if stale {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("aries hdr scene"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_SCENE_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("aries hdr present bind group"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                ],
            });
            self.scene = Some(SceneTexture {
                view,
                bind_group,
                width,
                height,
            });
        }
        self.scene.as_ref().expect("scene texture was just made").view.clone()
    }

    pub(super) fn drop_scene(&mut self) {
        self.scene = None;
    }

    /// Converts the scene texture into `swapchain_view` and submits the pass.
    pub(super) fn present(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        swapchain_view: &wgpu::TextureView,
    ) {
        let Some(scene) = self.scene.as_ref() else {
            return;
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("aries hdr present"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("aries hdr present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: swapchain_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &scene.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}
