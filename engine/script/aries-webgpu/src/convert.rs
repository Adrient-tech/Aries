//! Conversions between WebGPU's string enums and wgpu types.
//!
//! The WebGPU binding passes numeric flag sets (`GPUBufferUsage`, ...)
//! straight through: wgpu defines its bit flags with the same values.

use wgpu::{
    AddressMode, BlendFactor, BlendOperation, CompareFunction, Face, FilterMode, FrontFace,
    IndexFormat, MipmapFilterMode, PrimitiveTopology, StencilOperation, TextureAspect,
    TextureDimension, TextureFormat, TextureViewDimension, VertexFormat, VertexStepMode,
};

macro_rules! table {
    ($parse:ident, $name:ident, $ty:ty, { $( $text:literal => $value:expr ),* $(,)? }) => {
        pub(crate) fn $parse(text: &str) -> Option<$ty> {
            match text {
                $( $text => Some($value), )*
                _ => None,
            }
        }

        #[allow(dead_code)]
        pub(crate) fn $name(value: $ty) -> &'static str {
            match value {
                $( v if v == $value => $text, )*
                _ => "unknown",
            }
        }
    };
}

table!(parse_texture_format, texture_format_name, TextureFormat, {
    "r8unorm" => TextureFormat::R8Unorm,
    "r8snorm" => TextureFormat::R8Snorm,
    "r8uint" => TextureFormat::R8Uint,
    "r8sint" => TextureFormat::R8Sint,
    "r16uint" => TextureFormat::R16Uint,
    "r16sint" => TextureFormat::R16Sint,
    "r16float" => TextureFormat::R16Float,
    "rg8unorm" => TextureFormat::Rg8Unorm,
    "rg8snorm" => TextureFormat::Rg8Snorm,
    "rg8uint" => TextureFormat::Rg8Uint,
    "rg8sint" => TextureFormat::Rg8Sint,
    "r32uint" => TextureFormat::R32Uint,
    "r32sint" => TextureFormat::R32Sint,
    "r32float" => TextureFormat::R32Float,
    "rg16uint" => TextureFormat::Rg16Uint,
    "rg16sint" => TextureFormat::Rg16Sint,
    "rg16float" => TextureFormat::Rg16Float,
    "rgba8unorm" => TextureFormat::Rgba8Unorm,
    "rgba8unorm-srgb" => TextureFormat::Rgba8UnormSrgb,
    "rgba8snorm" => TextureFormat::Rgba8Snorm,
    "rgba8uint" => TextureFormat::Rgba8Uint,
    "rgba8sint" => TextureFormat::Rgba8Sint,
    "bgra8unorm" => TextureFormat::Bgra8Unorm,
    "bgra8unorm-srgb" => TextureFormat::Bgra8UnormSrgb,
    "rgb9e5ufloat" => TextureFormat::Rgb9e5Ufloat,
    "rgb10a2uint" => TextureFormat::Rgb10a2Uint,
    "rgb10a2unorm" => TextureFormat::Rgb10a2Unorm,
    "rg11b10ufloat" => TextureFormat::Rg11b10Ufloat,
    "rg32uint" => TextureFormat::Rg32Uint,
    "rg32sint" => TextureFormat::Rg32Sint,
    "rg32float" => TextureFormat::Rg32Float,
    "rgba16uint" => TextureFormat::Rgba16Uint,
    "rgba16sint" => TextureFormat::Rgba16Sint,
    "rgba16float" => TextureFormat::Rgba16Float,
    "rgba32uint" => TextureFormat::Rgba32Uint,
    "rgba32sint" => TextureFormat::Rgba32Sint,
    "rgba32float" => TextureFormat::Rgba32Float,
    "stencil8" => TextureFormat::Stencil8,
    "depth16unorm" => TextureFormat::Depth16Unorm,
    "depth24plus" => TextureFormat::Depth24Plus,
    "depth24plus-stencil8" => TextureFormat::Depth24PlusStencil8,
    "depth32float" => TextureFormat::Depth32Float,
    "depth32float-stencil8" => TextureFormat::Depth32FloatStencil8,
    "bc1-rgba-unorm" => TextureFormat::Bc1RgbaUnorm,
    "bc1-rgba-unorm-srgb" => TextureFormat::Bc1RgbaUnormSrgb,
    "bc2-rgba-unorm" => TextureFormat::Bc2RgbaUnorm,
    "bc2-rgba-unorm-srgb" => TextureFormat::Bc2RgbaUnormSrgb,
    "bc3-rgba-unorm" => TextureFormat::Bc3RgbaUnorm,
    "bc3-rgba-unorm-srgb" => TextureFormat::Bc3RgbaUnormSrgb,
    "bc4-r-unorm" => TextureFormat::Bc4RUnorm,
    "bc4-r-snorm" => TextureFormat::Bc4RSnorm,
    "bc5-rg-unorm" => TextureFormat::Bc5RgUnorm,
    "bc5-rg-snorm" => TextureFormat::Bc5RgSnorm,
    "bc6h-rgb-ufloat" => TextureFormat::Bc6hRgbUfloat,
    "bc6h-rgb-float" => TextureFormat::Bc6hRgbFloat,
    "bc7-rgba-unorm" => TextureFormat::Bc7RgbaUnorm,
    "bc7-rgba-unorm-srgb" => TextureFormat::Bc7RgbaUnormSrgb,
});

table!(parse_vertex_format, vertex_format_name, VertexFormat, {
    "uint8x2" => VertexFormat::Uint8x2,
    "uint8x4" => VertexFormat::Uint8x4,
    "sint8x2" => VertexFormat::Sint8x2,
    "sint8x4" => VertexFormat::Sint8x4,
    "unorm8x2" => VertexFormat::Unorm8x2,
    "unorm8x4" => VertexFormat::Unorm8x4,
    "snorm8x2" => VertexFormat::Snorm8x2,
    "snorm8x4" => VertexFormat::Snorm8x4,
    "uint16x2" => VertexFormat::Uint16x2,
    "uint16x4" => VertexFormat::Uint16x4,
    "sint16x2" => VertexFormat::Sint16x2,
    "sint16x4" => VertexFormat::Sint16x4,
    "unorm16x2" => VertexFormat::Unorm16x2,
    "unorm16x4" => VertexFormat::Unorm16x4,
    "snorm16x2" => VertexFormat::Snorm16x2,
    "snorm16x4" => VertexFormat::Snorm16x4,
    "float16x2" => VertexFormat::Float16x2,
    "float16x4" => VertexFormat::Float16x4,
    "float32" => VertexFormat::Float32,
    "float32x2" => VertexFormat::Float32x2,
    "float32x3" => VertexFormat::Float32x3,
    "float32x4" => VertexFormat::Float32x4,
    "uint32" => VertexFormat::Uint32,
    "uint32x2" => VertexFormat::Uint32x2,
    "uint32x3" => VertexFormat::Uint32x3,
    "uint32x4" => VertexFormat::Uint32x4,
    "sint32" => VertexFormat::Sint32,
    "sint32x2" => VertexFormat::Sint32x2,
    "sint32x3" => VertexFormat::Sint32x3,
    "sint32x4" => VertexFormat::Sint32x4,
    "unorm10-10-10-2" => VertexFormat::Unorm10_10_10_2,
});

table!(parse_texture_dimension, texture_dimension_name, TextureDimension, {
    "1d" => TextureDimension::D1,
    "2d" => TextureDimension::D2,
    "3d" => TextureDimension::D3,
});

table!(parse_view_dimension, view_dimension_name, TextureViewDimension, {
    "1d" => TextureViewDimension::D1,
    "2d" => TextureViewDimension::D2,
    "2d-array" => TextureViewDimension::D2Array,
    "cube" => TextureViewDimension::Cube,
    "cube-array" => TextureViewDimension::CubeArray,
    "3d" => TextureViewDimension::D3,
});

table!(parse_aspect, aspect_name, TextureAspect, {
    "all" => TextureAspect::All,
    "stencil-only" => TextureAspect::StencilOnly,
    "depth-only" => TextureAspect::DepthOnly,
});

table!(parse_address_mode, address_mode_name, AddressMode, {
    "clamp-to-edge" => AddressMode::ClampToEdge,
    "repeat" => AddressMode::Repeat,
    "mirror-repeat" => AddressMode::MirrorRepeat,
});

table!(parse_filter_mode, filter_mode_name, FilterMode, {
    "nearest" => FilterMode::Nearest,
    "linear" => FilterMode::Linear,
});

table!(parse_mipmap_filter, mipmap_filter_name, MipmapFilterMode, {
    "nearest" => MipmapFilterMode::Nearest,
    "linear" => MipmapFilterMode::Linear,
});

table!(parse_compare, compare_name, CompareFunction, {
    "never" => CompareFunction::Never,
    "less" => CompareFunction::Less,
    "equal" => CompareFunction::Equal,
    "less-equal" => CompareFunction::LessEqual,
    "greater" => CompareFunction::Greater,
    "not-equal" => CompareFunction::NotEqual,
    "greater-equal" => CompareFunction::GreaterEqual,
    "always" => CompareFunction::Always,
});

table!(parse_blend_factor, blend_factor_name, BlendFactor, {
    "zero" => BlendFactor::Zero,
    "one" => BlendFactor::One,
    "src" => BlendFactor::Src,
    "one-minus-src" => BlendFactor::OneMinusSrc,
    "src-alpha" => BlendFactor::SrcAlpha,
    "one-minus-src-alpha" => BlendFactor::OneMinusSrcAlpha,
    "dst" => BlendFactor::Dst,
    "one-minus-dst" => BlendFactor::OneMinusDst,
    "dst-alpha" => BlendFactor::DstAlpha,
    "one-minus-dst-alpha" => BlendFactor::OneMinusDstAlpha,
    "src-alpha-saturated" => BlendFactor::SrcAlphaSaturated,
    "constant" => BlendFactor::Constant,
    "one-minus-constant" => BlendFactor::OneMinusConstant,
});

table!(parse_blend_operation, blend_operation_name, BlendOperation, {
    "add" => BlendOperation::Add,
    "subtract" => BlendOperation::Subtract,
    "reverse-subtract" => BlendOperation::ReverseSubtract,
    "min" => BlendOperation::Min,
    "max" => BlendOperation::Max,
});

table!(parse_topology, topology_name, PrimitiveTopology, {
    "point-list" => PrimitiveTopology::PointList,
    "line-list" => PrimitiveTopology::LineList,
    "line-strip" => PrimitiveTopology::LineStrip,
    "triangle-list" => PrimitiveTopology::TriangleList,
    "triangle-strip" => PrimitiveTopology::TriangleStrip,
});

table!(parse_index_format, index_format_name, IndexFormat, {
    "uint16" => IndexFormat::Uint16,
    "uint32" => IndexFormat::Uint32,
});

table!(parse_front_face, front_face_name, FrontFace, {
    "ccw" => FrontFace::Ccw,
    "cw" => FrontFace::Cw,
});

table!(parse_face, face_name, Face, {
    "front" => Face::Front,
    "back" => Face::Back,
});

table!(parse_step_mode, step_mode_name, VertexStepMode, {
    "vertex" => VertexStepMode::Vertex,
    "instance" => VertexStepMode::Instance,
});

table!(parse_stencil_operation, stencil_operation_name, StencilOperation, {
    "keep" => StencilOperation::Keep,
    "zero" => StencilOperation::Zero,
    "replace" => StencilOperation::Replace,
    "invert" => StencilOperation::Invert,
    "increment-clamp" => StencilOperation::IncrementClamp,
    "decrement-clamp" => StencilOperation::DecrementClamp,
    "increment-wrap" => StencilOperation::IncrementWrap,
    "decrement-wrap" => StencilOperation::DecrementWrap,
});

/// Features the binding exposes: WebGPU name and the wgpu flag behind it.
pub(crate) const FEATURES: &[(&str, wgpu::Features)] = &[
    ("depth-clip-control", wgpu::Features::DEPTH_CLIP_CONTROL),
    ("depth32float-stencil8", wgpu::Features::DEPTH32FLOAT_STENCIL8),
    ("texture-compression-bc", wgpu::Features::TEXTURE_COMPRESSION_BC),
    ("indirect-first-instance", wgpu::Features::INDIRECT_FIRST_INSTANCE),
    ("shader-f16", wgpu::Features::SHADER_F16),
    ("rg11b10ufloat-renderable", wgpu::Features::RG11B10UFLOAT_RENDERABLE),
    ("bgra8unorm-storage", wgpu::Features::BGRA8UNORM_STORAGE),
    ("float32-filterable", wgpu::Features::FLOAT32_FILTERABLE),
];
