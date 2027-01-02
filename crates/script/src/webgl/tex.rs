//! Texture and renderbuffer images: internal formats, pixel unpacking
//! (`texImage*` sources) and packing (`readPixels`), mipmap generation and
//! the sampler used by shaders (filters, wraps, LOD, cube faces, 3D and
//! array textures, depth comparison).
//!
//! Every image level stores its texels either as bytes (8-bit normalized
//! formats, sRGB ones still encoded) or as `f32` (float, integer, depth and
//! other wide formats), `format.channels` components per texel. Integer
//! texels hold their 32 bits as an `f32`, like the slots of a shader.

use std::sync::LazyLock;

use super::lanes::{from_i32, to_i32};

/// GL enums of formats, types and texture parameters.
#[allow(dead_code)]
pub mod e {
    pub const BYTE: u32 = 0x1400;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const SHORT: u32 = 0x1402;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const INT: u32 = 0x1404;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const FLOAT: u32 = 0x1406;
    pub const HALF_FLOAT: u32 = 0x140B;
    pub const HALF_FLOAT_OES: u32 = 0x8D61;
    pub const UNSIGNED_SHORT_4_4_4_4: u32 = 0x8033;
    pub const UNSIGNED_SHORT_5_5_5_1: u32 = 0x8034;
    pub const UNSIGNED_SHORT_5_6_5: u32 = 0x8363;
    pub const UNSIGNED_INT_2_10_10_10_REV: u32 = 0x8368;
    pub const UNSIGNED_INT_10F_11F_11F_REV: u32 = 0x8C3B;
    pub const UNSIGNED_INT_5_9_9_9_REV: u32 = 0x8C3E;
    pub const UNSIGNED_INT_24_8: u32 = 0x84FA;
    pub const FLOAT_32_UNSIGNED_INT_24_8_REV: u32 = 0x8DAD;

    pub const DEPTH_COMPONENT: u32 = 0x1902;
    pub const RED: u32 = 0x1903;
    pub const ALPHA: u32 = 0x1906;
    pub const RGB: u32 = 0x1907;
    pub const RGBA: u32 = 0x1908;
    pub const LUMINANCE: u32 = 0x1909;
    pub const LUMINANCE_ALPHA: u32 = 0x190A;
    pub const RG: u32 = 0x8227;
    pub const RG_INTEGER: u32 = 0x8228;
    pub const RED_INTEGER: u32 = 0x8D94;
    pub const RGB_INTEGER: u32 = 0x8D98;
    pub const RGBA_INTEGER: u32 = 0x8D99;
    pub const DEPTH_STENCIL: u32 = 0x84F9;
    pub const STENCIL_INDEX8: u32 = 0x8D48;
    pub const SRGB_EXT: u32 = 0x8C40;
    pub const SRGB_ALPHA_EXT: u32 = 0x8C42;

    pub const R8: u32 = 0x8229;
    pub const RG8: u32 = 0x822B;
    pub const RGB8: u32 = 0x8051;
    pub const RGBA8: u32 = 0x8058;
    pub const SRGB8: u32 = 0x8C41;
    pub const SRGB8_ALPHA8: u32 = 0x8C43;
    pub const RGBA4: u32 = 0x8056;
    pub const RGB5_A1: u32 = 0x8057;
    pub const RGB565: u32 = 0x8D62;
    pub const RGB10_A2: u32 = 0x8059;
    pub const RGB10_A2UI: u32 = 0x906F;
    pub const R8_SNORM: u32 = 0x8F94;
    pub const RG8_SNORM: u32 = 0x8F95;
    pub const RGB8_SNORM: u32 = 0x8F96;
    pub const RGBA8_SNORM: u32 = 0x8F97;
    pub const R16F: u32 = 0x822D;
    pub const RG16F: u32 = 0x822F;
    pub const RGB16F: u32 = 0x881B;
    pub const RGBA16F: u32 = 0x881A;
    pub const R32F: u32 = 0x822E;
    pub const RG32F: u32 = 0x8230;
    pub const RGB32F: u32 = 0x8815;
    pub const RGBA32F: u32 = 0x8814;
    pub const R11F_G11F_B10F: u32 = 0x8C3A;
    pub const RGB9_E5: u32 = 0x8C3D;
    pub const R8I: u32 = 0x8231;
    pub const R8UI: u32 = 0x8232;
    pub const R16I: u32 = 0x8233;
    pub const R16UI: u32 = 0x8234;
    pub const R32I: u32 = 0x8235;
    pub const R32UI: u32 = 0x8236;
    pub const RG8I: u32 = 0x8237;
    pub const RG8UI: u32 = 0x8238;
    pub const RG16I: u32 = 0x8239;
    pub const RG16UI: u32 = 0x823A;
    pub const RG32I: u32 = 0x823B;
    pub const RG32UI: u32 = 0x823C;
    pub const RGB8I: u32 = 0x8D8F;
    pub const RGB8UI: u32 = 0x8D7D;
    pub const RGB16I: u32 = 0x8D89;
    pub const RGB16UI: u32 = 0x8D77;
    pub const RGB32I: u32 = 0x8D83;
    pub const RGB32UI: u32 = 0x8D71;
    pub const RGBA8I: u32 = 0x8D8E;
    pub const RGBA8UI: u32 = 0x8D7C;
    pub const RGBA16I: u32 = 0x8D88;
    pub const RGBA16UI: u32 = 0x8D76;
    pub const RGBA32I: u32 = 0x8D82;
    pub const RGBA32UI: u32 = 0x8D70;
    pub const DEPTH_COMPONENT16: u32 = 0x81A5;
    pub const DEPTH_COMPONENT24: u32 = 0x81A6;
    pub const DEPTH_COMPONENT32F: u32 = 0x8CAC;
    pub const DEPTH24_STENCIL8: u32 = 0x88F0;
    pub const DEPTH32F_STENCIL8: u32 = 0x8CAD;

    pub const NEAREST: u32 = 0x2600;
    pub const LINEAR: u32 = 0x2601;
    pub const NEAREST_MIPMAP_NEAREST: u32 = 0x2700;
    pub const LINEAR_MIPMAP_NEAREST: u32 = 0x2701;
    pub const NEAREST_MIPMAP_LINEAR: u32 = 0x2702;
    pub const LINEAR_MIPMAP_LINEAR: u32 = 0x2703;
    pub const REPEAT: u32 = 0x2901;
    pub const CLAMP_TO_EDGE: u32 = 0x812F;
    pub const MIRRORED_REPEAT: u32 = 0x8370;

    pub const NEVER: u32 = 0x200;
    pub const LESS: u32 = 0x201;
    pub const EQUAL: u32 = 0x202;
    pub const LEQUAL: u32 = 0x203;
    pub const GREATER: u32 = 0x204;
    pub const NOTEQUAL: u32 = 0x205;
    pub const GEQUAL: u32 = 0x206;
    pub const ALWAYS: u32 = 0x207;
}

/// How a format's texels read back in a shader.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Normalized fixed point (stored as bytes or as floats).
    Unorm,
    Snorm,
    Float,
    Int,
    UInt,
    Depth,
    DepthStencil,
    Stencil,
}

/// A sized (or WebGL 1 unsized) internal format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    /// The GL enum the page used (reported back by queries).
    pub internal: u32,
    pub kind: Kind,
    /// Stored components per texel.
    pub channels: u8,
    pub srgb: bool,
    /// Texels are stored as `f32` (otherwise bytes).
    pub float: bool,
    /// Colour-renderable without extensions.
    pub renderable: bool,
    /// Colour-renderable once `EXT_color_buffer_float` (or the half-float
    /// variant) is enabled.
    pub float_renderable: bool,
    /// Bits per red/green/blue/alpha/depth/stencil component (queries).
    pub bits: [u8; 6],
}

impl Format {
    pub fn is_integer(&self) -> bool {
        matches!(self.kind, Kind::Int | Kind::UInt)
    }

    /// Bytes one texel takes in memory.
    pub fn texel_bytes(&self) -> u64 {
        u64::from(self.channels) * if self.float { 4 } else { 1 } + u64::from(self.has_stencil())
    }

    /// What a component the format lacks reads as in alpha.
    #[inline]
    pub fn one(&self) -> f32 {
        if self.is_integer() { from_i32(1) } else { 1.0 }
    }

    /// An integer slot limited to the range of component `k`.
    #[inline]
    pub fn clamp_int(&self, k: usize, v: f32) -> f32 {
        let unused = 32 - u32::from(self.bits[k.min(3)]).clamp(1, 32);
        if self.kind == Kind::UInt {
            f32::from_bits(v.to_bits().min(u32::MAX >> unused))
        } else {
            from_i32(to_i32(v).clamp(i32::MIN >> unused, i32::MAX >> unused))
        }
    }

    pub fn is_depth(&self) -> bool {
        matches!(self.kind, Kind::Depth | Kind::DepthStencil)
    }

    pub fn has_stencil(&self) -> bool {
        matches!(self.kind, Kind::DepthStencil | Kind::Stencil)
    }

    pub fn is_color(&self) -> bool {
        !matches!(self.kind, Kind::Depth | Kind::DepthStencil | Kind::Stencil)
    }

    /// Filterable with LINEAR (integer textures never are).
    pub fn filterable(&self) -> bool {
        !self.is_integer()
    }

    /// The format `readPixels` reads without conversion
    /// (`IMPLEMENTATION_COLOR_READ_FORMAT/TYPE`).
    pub fn read_format(&self) -> (u32, u32) {
        let format = match (self.kind, self.channels) {
            (Kind::Int | Kind::UInt, 1) => e::RED_INTEGER,
            (Kind::Int | Kind::UInt, 2) => e::RG_INTEGER,
            (Kind::Int | Kind::UInt, _) => e::RGBA_INTEGER,
            (Kind::Float, 1) => e::RED,
            (Kind::Float, 2) => e::RG,
            _ => e::RGBA,
        };
        let ty = match self.kind {
            Kind::Int => e::INT,
            Kind::UInt => e::UNSIGNED_INT,
            Kind::Float
                if self.internal == e::RGBA16F
                    || self.internal == e::RG16F
                    || self.internal == e::R16F =>
            {
                e::HALF_FLOAT
            }
            Kind::Float => e::FLOAT,
            _ => e::UNSIGNED_BYTE,
        };
        (format, ty)
    }
}

const fn fmt(
    internal: u32,
    kind: Kind,
    channels: u8,
    float: bool,
    renderable: bool,
    float_renderable: bool,
    bits: [u8; 6],
) -> Format {
    Format {
        internal,
        kind,
        channels,
        srgb: false,
        float,
        renderable,
        float_renderable,
        bits,
    }
}

/// Format description of an internal format enum (`None`: unsupported).
pub fn info(internal: u32) -> Option<Format> {
    use Kind::*;
    let f = match internal {
        // WebGL 1 unsized formats (stored as RGBA bytes).
        e::RGBA => fmt(internal, Unorm, 4, false, true, false, [8, 8, 8, 8, 0, 0]),
        e::RGB => fmt(internal, Unorm, 4, false, true, false, [8, 8, 8, 0, 0, 0]),
        e::LUMINANCE | e::ALPHA | e::LUMINANCE_ALPHA => {
            fmt(internal, Unorm, 4, false, false, false, [8, 8, 8, 8, 0, 0])
        }
        e::RGBA8 => fmt(internal, Unorm, 4, false, true, false, [8, 8, 8, 8, 0, 0]),
        e::RGB8 => fmt(internal, Unorm, 4, false, true, false, [8, 8, 8, 0, 0, 0]),
        e::RG8 => fmt(internal, Unorm, 2, false, true, false, [8, 8, 0, 0, 0, 0]),
        e::R8 => fmt(internal, Unorm, 1, false, true, false, [8, 0, 0, 0, 0, 0]),
        e::RGBA4 => fmt(internal, Unorm, 4, false, true, false, [4, 4, 4, 4, 0, 0]),
        e::RGB5_A1 => fmt(internal, Unorm, 4, false, true, false, [5, 5, 5, 1, 0, 0]),
        e::RGB565 => fmt(internal, Unorm, 4, false, true, false, [5, 6, 5, 0, 0, 0]),
        e::SRGB8_ALPHA8 | e::SRGB_ALPHA_EXT => Format {
            srgb: true,
            ..fmt(internal, Unorm, 4, false, true, false, [8, 8, 8, 8, 0, 0])
        },
        e::SRGB8 | e::SRGB_EXT => Format {
            srgb: true,
            ..fmt(internal, Unorm, 4, false, false, false, [8, 8, 8, 0, 0, 0])
        },
        e::RGB10_A2 => fmt(internal, Unorm, 4, true, true, false, [10, 10, 10, 2, 0, 0]),
        e::R8_SNORM => fmt(internal, Snorm, 1, true, false, false, [8, 0, 0, 0, 0, 0]),
        e::RG8_SNORM => fmt(internal, Snorm, 2, true, false, false, [8, 8, 0, 0, 0, 0]),
        e::RGB8_SNORM => fmt(internal, Snorm, 3, true, false, false, [8, 8, 8, 0, 0, 0]),
        e::RGBA8_SNORM => fmt(internal, Snorm, 4, true, false, false, [8, 8, 8, 8, 0, 0]),
        e::R16F => fmt(internal, Float, 1, true, false, true, [16, 0, 0, 0, 0, 0]),
        e::RG16F => fmt(internal, Float, 2, true, false, true, [16, 16, 0, 0, 0, 0]),
        e::RGB16F => fmt(
            internal,
            Float,
            3,
            true,
            false,
            false,
            [16, 16, 16, 0, 0, 0],
        ),
        e::RGBA16F => fmt(
            internal,
            Float,
            4,
            true,
            false,
            true,
            [16, 16, 16, 16, 0, 0],
        ),
        e::R32F => fmt(internal, Float, 1, true, false, true, [32, 0, 0, 0, 0, 0]),
        e::RG32F => fmt(internal, Float, 2, true, false, true, [32, 32, 0, 0, 0, 0]),
        e::RGB32F => fmt(
            internal,
            Float,
            3,
            true,
            false,
            false,
            [32, 32, 32, 0, 0, 0],
        ),
        e::RGBA32F => fmt(
            internal,
            Float,
            4,
            true,
            false,
            true,
            [32, 32, 32, 32, 0, 0],
        ),
        e::R11F_G11F_B10F => fmt(internal, Float, 3, true, false, true, [11, 11, 10, 0, 0, 0]),
        e::RGB9_E5 => fmt(internal, Float, 3, true, false, false, [9, 9, 9, 0, 0, 0]),
        e::R8I => fmt(internal, Int, 1, true, true, false, [8, 0, 0, 0, 0, 0]),
        e::R8UI => fmt(internal, UInt, 1, true, true, false, [8, 0, 0, 0, 0, 0]),
        e::R16I => fmt(internal, Int, 1, true, true, false, [16, 0, 0, 0, 0, 0]),
        e::R16UI => fmt(internal, UInt, 1, true, true, false, [16, 0, 0, 0, 0, 0]),
        e::R32I => fmt(internal, Int, 1, true, true, false, [32, 0, 0, 0, 0, 0]),
        e::R32UI => fmt(internal, UInt, 1, true, true, false, [32, 0, 0, 0, 0, 0]),
        e::RG8I => fmt(internal, Int, 2, true, true, false, [8, 8, 0, 0, 0, 0]),
        e::RG8UI => fmt(internal, UInt, 2, true, true, false, [8, 8, 0, 0, 0, 0]),
        e::RG16I => fmt(internal, Int, 2, true, true, false, [16, 16, 0, 0, 0, 0]),
        e::RG16UI => fmt(internal, UInt, 2, true, true, false, [16, 16, 0, 0, 0, 0]),
        e::RG32I => fmt(internal, Int, 2, true, true, false, [32, 32, 0, 0, 0, 0]),
        e::RG32UI => fmt(internal, UInt, 2, true, true, false, [32, 32, 0, 0, 0, 0]),
        e::RGB8I => fmt(internal, Int, 3, true, false, false, [8, 8, 8, 0, 0, 0]),
        e::RGB8UI => fmt(internal, UInt, 3, true, false, false, [8, 8, 8, 0, 0, 0]),
        e::RGB16I => fmt(internal, Int, 3, true, false, false, [16, 16, 16, 0, 0, 0]),
        e::RGB16UI => fmt(internal, UInt, 3, true, false, false, [16, 16, 16, 0, 0, 0]),
        e::RGB32I => fmt(internal, Int, 3, true, false, false, [32, 32, 32, 0, 0, 0]),
        e::RGB32UI => fmt(internal, UInt, 3, true, false, false, [32, 32, 32, 0, 0, 0]),
        e::RGBA8I => fmt(internal, Int, 4, true, true, false, [8, 8, 8, 8, 0, 0]),
        e::RGBA8UI => fmt(internal, UInt, 4, true, true, false, [8, 8, 8, 8, 0, 0]),
        e::RGBA16I => fmt(internal, Int, 4, true, true, false, [16, 16, 16, 16, 0, 0]),
        e::RGBA16UI => fmt(internal, UInt, 4, true, true, false, [16, 16, 16, 16, 0, 0]),
        e::RGBA32I => fmt(internal, Int, 4, true, true, false, [32, 32, 32, 32, 0, 0]),
        e::RGBA32UI => fmt(internal, UInt, 4, true, true, false, [32, 32, 32, 32, 0, 0]),
        e::RGB10_A2UI => fmt(internal, UInt, 4, true, true, false, [10, 10, 10, 2, 0, 0]),
        e::DEPTH_COMPONENT16 => fmt(internal, Depth, 1, true, false, false, [0, 0, 0, 0, 16, 0]),
        e::DEPTH_COMPONENT24 | e::DEPTH_COMPONENT => {
            fmt(internal, Depth, 1, true, false, false, [0, 0, 0, 0, 24, 0])
        }
        e::DEPTH_COMPONENT32F => fmt(internal, Depth, 1, true, false, false, [0, 0, 0, 0, 32, 0]),
        e::DEPTH24_STENCIL8 | e::DEPTH_STENCIL => fmt(
            internal,
            DepthStencil,
            1,
            true,
            false,
            false,
            [0, 0, 0, 0, 24, 8],
        ),
        e::DEPTH32F_STENCIL8 => fmt(
            internal,
            DepthStencil,
            1,
            true,
            false,
            false,
            [0, 0, 0, 0, 32, 8],
        ),
        e::STENCIL_INDEX8 => fmt(
            internal,
            Stencil,
            0,
            false,
            false,
            false,
            [0, 0, 0, 0, 0, 8],
        ),
        _ => return None,
    };
    Some(f)
}

/// The internal format of an unsized WebGL 1 style `texImage2D(…, format,
/// …, format, type, …)` call (WebGL 2 accepts these too).
pub fn unsized_internal(format: u32, ty: u32) -> Option<u32> {
    Some(match (format, ty) {
        (e::RGBA | e::RGB | e::LUMINANCE | e::ALPHA | e::LUMINANCE_ALPHA, e::UNSIGNED_BYTE) => {
            format
        }
        (e::RGBA, e::UNSIGNED_SHORT_4_4_4_4 | e::UNSIGNED_SHORT_5_5_5_1) => e::RGBA,
        (e::RGB, e::UNSIGNED_SHORT_5_6_5) => e::RGB,
        // OES_texture_float / half float (and WebGL 2's legacy acceptance).
        (e::RGBA, e::FLOAT) => e::RGBA32F,
        (e::RGB, e::FLOAT) => e::RGB32F,
        (e::RGBA, e::HALF_FLOAT | e::HALF_FLOAT_OES) => e::RGBA16F,
        (e::RGB, e::HALF_FLOAT | e::HALF_FLOAT_OES) => e::RGB16F,
        (
            e::LUMINANCE | e::ALPHA | e::LUMINANCE_ALPHA,
            e::FLOAT | e::HALF_FLOAT | e::HALF_FLOAT_OES,
        ) => format,
        (e::DEPTH_COMPONENT, e::UNSIGNED_SHORT | e::UNSIGNED_INT) => e::DEPTH_COMPONENT,
        (e::DEPTH_STENCIL, e::UNSIGNED_INT_24_8) => e::DEPTH_STENCIL,
        (e::SRGB_EXT, e::UNSIGNED_BYTE) => e::SRGB_EXT,
        (e::SRGB_ALPHA_EXT, e::UNSIGNED_BYTE) => e::SRGB_ALPHA_EXT,
        _ => return None,
    })
}

/// Components of a client pixel format.
pub fn format_components(format: u32) -> Option<usize> {
    Some(match format {
        e::RGBA | e::RGBA_INTEGER | e::SRGB_ALPHA_EXT => 4,
        e::RGB | e::RGB_INTEGER | e::SRGB_EXT => 3,
        e::RG | e::RG_INTEGER | e::LUMINANCE_ALPHA | e::DEPTH_STENCIL => 2,
        e::RED | e::RED_INTEGER | e::ALPHA | e::LUMINANCE | e::DEPTH_COMPONENT => 1,
        _ => return None,
    })
}

/// Bytes of one client pixel of `format`/`type`.
pub fn pixel_bytes(format: u32, ty: u32) -> Option<usize> {
    let comps = format_components(format)?;
    Some(match ty {
        e::UNSIGNED_BYTE | e::BYTE => comps,
        e::UNSIGNED_SHORT | e::SHORT | e::HALF_FLOAT | e::HALF_FLOAT_OES => comps * 2,
        e::UNSIGNED_INT | e::INT | e::FLOAT => comps * 4,
        e::UNSIGNED_SHORT_4_4_4_4 | e::UNSIGNED_SHORT_5_5_5_1 | e::UNSIGNED_SHORT_5_6_5 => 2,
        e::UNSIGNED_INT_2_10_10_10_REV
        | e::UNSIGNED_INT_10F_11F_11F_REV
        | e::UNSIGNED_INT_5_9_9_9_REV
        | e::UNSIGNED_INT_24_8 => 4,
        e::FLOAT_32_UNSIGNED_INT_24_8_REV => 8,
        _ => return None,
    })
}

#[derive(Clone, Debug)]
pub enum Texels {
    U8(Vec<u8>),
    F32(Vec<f32>),
}

/// One mip level (all layers/faces/slices of it).
#[derive(Clone, Debug)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    /// Depth (3D), layer count (2D array), 6 (cube map faces) or 1.
    pub d: u32,
    /// Texels per pixel, stored next to each other (multisampled render
    /// targets; 1 for everything shaders read).
    pub samples: u32,
    pub format: Format,
    pub data: Texels,
    /// Stencil values of depth-stencil and stencil formats.
    pub stencil: Vec<u8>,
    /// The texels are on the graphics card (and neither in `data` nor in
    /// `stencil`).
    pub card: Option<std::sync::Arc<super::card::CardImage>>,
}

/// Texel budget of one image (≈ 64 Mi texels): larger requests report
/// `OUT_OF_MEMORY` instead of aborting the process.
pub const MAX_TEXELS: u64 = 1 << 26;

/// Bytes one `readPixels` may return.
const MAX_PACKED: usize = 1 << 30;

impl Image {
    pub fn new(format: Format, w: u32, h: u32, d: u32) -> Option<Image> {
        let texels = u64::from(w)
            .saturating_mul(u64::from(h))
            .saturating_mul(u64::from(d.max(1)));
        if texels > MAX_TEXELS {
            return None;
        }
        let n = texels as usize * format.channels as usize;
        let data = if format.float {
            Texels::F32(vec![0.0; n])
        } else {
            Texels::U8(vec![0; n])
        };
        let stencil = if format.has_stencil() {
            vec![0; texels as usize]
        } else {
            Vec::new()
        };
        Some(Image {
            w,
            h,
            d: d.max(1),
            samples: 1,
            format,
            data,
            stencil,
            card: None,
        })
    }

    /// An image without pixels of a known format.
    pub fn empty(format: u32) -> Image {
        let format = info(format).expect("a known format");
        Image::new(format, 0, 0, 1).expect("nothing to allocate")
    }

    /// A render target with `samples` texels per pixel (depths are 1).
    pub fn multisampled(format: Format, w: u32, h: u32, samples: u32) -> Option<Image> {
        let mut image = Image::new(format, w, h, samples)?;
        image.d = 1;
        image.samples = samples.max(1);
        if let Texels::F32(d) = &mut image.data
            && format.is_depth()
        {
            d.fill(1.0);
        }
        Some(image)
    }

    /// Average the samples of `source`, an image of the same format and size.
    /// (Depth, stencil and integers have no average: their first sample.)
    pub fn resolve_from(&mut self, source: &Image) {
        let (c, n) = (self.format.channels as usize, source.samples as usize);
        let first = !self.format.is_color() || self.format.is_integer();
        match (&mut self.data, &source.data) {
            (Texels::U8(out), Texels::U8(from)) if c == 4 && n == 4 && !self.format.srgb => {
                let pixels = from.as_chunks::<16>().0;
                for (out, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
                    for k in 0..4 {
                        let sum = u16::from(s[k])
                            + u16::from(s[k + 4])
                            + u16::from(s[k + 8])
                            + u16::from(s[k + 12]);
                        // (Halves round down, as on a GPU.)
                        out[k] = ((sum + 1) >> 2) as u8;
                    }
                }
            }
            (Texels::U8(out), Texels::U8(from)) if c > 0 => {
                let lut = srgb_lut();
                for (out, s) in out.chunks_exact_mut(c).zip(from.chunks_exact(c * n)) {
                    for (k, out) in out.iter_mut().enumerate() {
                        let values = s[k..].iter().step_by(c);
                        *out = if self.format.srgb && k < 3 {
                            let sum: f32 = values.map(|v| lut[*v as usize]).sum();
                            (linear_to_srgb(sum / n as f32) * 255.0).round() as u8
                        } else {
                            let sum: usize = values.map(|v| *v as usize).sum();
                            ((sum + (n - 1) / 2) / n) as u8
                        };
                    }
                }
            }
            (Texels::F32(out), Texels::F32(from)) if c > 0 => {
                for (out, s) in out.chunks_exact_mut(c).zip(from.chunks_exact(c * n)) {
                    if first || n == 1 {
                        out.copy_from_slice(&s[..c]);
                        continue;
                    }
                    for (k, out) in out.iter_mut().enumerate() {
                        *out = s[k..].iter().step_by(c).sum::<f32>() / n as f32;
                    }
                }
            }
            _ => {}
        }
        for (out, s) in self.stencil.iter_mut().zip(source.stencil.chunks_exact(n)) {
            *out = s[0];
        }
    }

    /// The image with one sample per pixel.
    pub fn resolved(image: std::sync::Arc<Image>) -> std::sync::Arc<Image> {
        if image.samples == 1 {
            return image;
        }
        let mut out = Image::new(image.format, image.w, image.h, 1).expect("smaller than before");
        out.resolve_from(&image);
        std::sync::Arc::new(out)
    }

    /// Memory of the texels.
    pub fn bytes(&self) -> u64 {
        self.texel_count() as u64 * self.format.texel_bytes()
    }

    pub fn texel_count(&self) -> usize {
        self.w as usize * self.h as usize * self.d as usize * self.samples as usize
    }

    /// Decoded texel at an in-range position (sRGB decoded, missing
    /// components filled with 0, 0, 1).
    #[inline]
    pub fn texel(&self, x: u32, y: u32, z: u32) -> [f32; 4] {
        let i = (z as usize * self.h as usize + y as usize) * self.w as usize + x as usize;
        let c = self.format.channels as usize;
        let mut out = [0.0, 0.0, 0.0, self.format.one()];
        match &self.data {
            Texels::U8(bytes) => {
                let Some(px) = bytes.get(i * c..i * c + c) else {
                    return out;
                };
                if self.format.srgb {
                    let lut = srgb_lut();
                    for k in 0..c.min(3) {
                        out[k] = lut[px[k] as usize];
                    }
                    if c == 4 {
                        out[3] = f32::from(px[3]) * (1.0 / 255.0);
                    }
                } else {
                    for k in 0..c {
                        out[k] = f32::from(px[k]) * (1.0 / 255.0);
                    }
                }
            }
            Texels::F32(values) => {
                if let Some(px) = values.get(i * c..i * c + c) {
                    out[..c].copy_from_slice(px);
                }
            }
        }
        out
    }

    /// Store a colour (straight RGBA, linear for sRGB formats) at texel `i`.
    #[inline]
    pub fn store(&mut self, i: usize, rgba: [f32; 4], mask: [bool; 4]) {
        let c = self.format.channels as usize;
        let srgb = self.format.srgb;
        store_into(&mut self.data, self.format, i * c, rgba, mask, srgb);
    }
}

/// Write `rgba` into a texel slice at component offset `at`.
#[inline]
pub fn store_into(
    data: &mut Texels,
    format: Format,
    at: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
    srgb: bool,
) {
    match data {
        Texels::U8(bytes) => store_bytes(bytes, format, at, rgba, mask, srgb),
        Texels::F32(values) => store_floats(values, format, at, rgba, mask),
    }
}

/// Write `rgba` into byte texels at component offset `at`.
#[inline]
pub fn store_bytes(
    bytes: &mut [u8],
    format: Format,
    at: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
    srgb: bool,
) {
    let c = format.channels as usize;
    let Some(px) = bytes.get_mut(at..at + c) else {
        return;
    };
    for k in 0..c {
        if !mask[k] {
            continue;
        }
        let v = if srgb && k < 3 {
            linear_to_srgb(rgba[k])
        } else {
            rgba[k]
        };
        px[k] = quantize(format, k, v);
    }
}

/// Write `rgba` into float texels at component offset `at`.
#[inline]
pub fn store_floats(
    values: &mut [f32],
    format: Format,
    at: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    let c = format.channels as usize;
    let Some(px) = values.get_mut(at..at + c) else {
        return;
    };
    for k in 0..c {
        if !mask[k] {
            continue;
        }
        px[k] = match format.kind {
            Kind::Unorm | Kind::Depth | Kind::DepthStencil => rgba[k].clamp(0.0, 1.0),
            Kind::Snorm => rgba[k].clamp(-1.0, 1.0),
            Kind::Int | Kind::UInt => format.clamp_int(k, rgba[k]),
            _ => rgba[k],
        };
    }
}

/// Round a normalized value to the format's bit depth (bytes).
#[inline]
fn quantize(format: Format, k: usize, v: f32) -> u8 {
    let bits = format.bits[k.min(3)];
    let v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    if bits > 0 && bits < 8 {
        let max = ((1u32 << bits) - 1) as f32;
        let q = (v * max).round() / max;
        (q * 255.0).round() as u8
    } else {
        (v * 255.0).round() as u8
    }
}

static SRGB_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    let mut t = [0.0f32; 256];
    for (i, slot) in t.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        *slot = if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        };
    }
    t
});

pub fn srgb_lut() -> &'static [f32; 256] {
    &SRGB_LUT
}

pub fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

pub fn f16_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = (h >> 10) & 0x1F;
    let frac = f32::from(h & 0x3FF);
    if exp == 0 {
        sign * frac * 2f32.powi(-24)
    } else if exp == 31 {
        if frac == 0.0 {
            sign * f32::INFINITY
        } else {
            f32::NAN
        }
    } else {
        sign * (1.0 + frac / 1024.0) * 2f32.powi(i32::from(exp) - 15)
    }
}

pub fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let frac = bits & 0x7F_FFFF;
    if exp == 255 {
        return sign | 0x7C00 | if frac != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 31 {
        return sign | 0x7C00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (frac | 0x80_0000) >> (14 - e);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    let half = sign | ((e as u16) << 10) | ((frac >> 13) as u16);
    // Round to nearest.
    if frac & 0x1000 != 0 { half + 1 } else { half }
}

fn f11_to_f32(v: u32, mant_bits: u32) -> f32 {
    let exp = (v >> mant_bits) & 0x1F;
    let mant = v & ((1 << mant_bits) - 1);
    let m = mant as f32 / (1u32 << mant_bits) as f32;
    if exp == 0 {
        m * 2f32.powi(-14)
    } else if exp == 31 {
        if mant == 0 { f32::INFINITY } else { f32::NAN }
    } else {
        (1.0 + m) * 2f32.powi(exp as i32 - 15)
    }
}

/// Pixel-store parameters for uploads (`UNPACK_*`) or reads (`PACK_*`).
#[derive(Clone, Copy, Debug)]
pub struct Store {
    pub alignment: u32,
    pub row_length: u32,
    pub image_height: u32,
    pub skip_pixels: u32,
    pub skip_rows: u32,
    pub skip_images: u32,
}

impl Default for Store {
    fn default() -> Store {
        Store {
            alignment: 4,
            row_length: 0,
            image_height: 0,
            skip_pixels: 0,
            skip_rows: 0,
            skip_images: 0,
        }
    }
}

impl Store {
    /// Byte stride of a row and of an image for `w×h` pixels of `bpp` bytes.
    pub fn strides(&self, w: u32, h: u32, bpp: usize) -> (usize, usize) {
        let row_pixels = if self.row_length > 0 {
            self.row_length
        } else {
            w
        } as usize;
        let align = self.alignment.max(1) as usize;
        let row = (row_pixels * bpp).div_ceil(align) * align;
        let rows = if self.image_height > 0 {
            self.image_height
        } else {
            h
        } as usize;
        (row, row * rows)
    }

    /// Bytes a `w×h×d` upload reads (the last row is not padded).
    pub fn required(&self, w: u32, h: u32, d: u32, bpp: usize) -> usize {
        if w == 0 || h == 0 || d == 0 {
            return 0;
        }
        let (row, image) = self.strides(w, h, bpp);
        (self.skip_images as usize + d as usize - 1) * image
            + (self.skip_rows as usize + h as usize - 1) * row
            + (self.skip_pixels as usize + w as usize) * bpp
    }
}

/// Upload options beyond the pixel store.
#[derive(Clone, Copy, Default)]
pub struct UploadFlags {
    pub flip_y: bool,
    /// Multiply colour by alpha (straight sources).
    pub premultiply: bool,
    /// Divide colour by alpha (premultiplied DOM sources the page wants
    /// straight).
    pub unpremultiply: bool,
}

/// Decode one client pixel into RGBA (normalized for unorm/float targets,
/// integer slots for integer targets), plus a stencil value.
#[inline]
#[allow(clippy::needless_range_loop)] // `k` also picks the source bytes
fn decode_pixel(src: &[u8], format: u32, ty: u32, integer: bool) -> ([f32; 4], u8) {
    let comps = format_components(format).unwrap_or(4);
    let mut c = [0.0f32; 4];
    let mut stencil = 0u8;
    let rd16 = |i: usize| u16::from_le_bytes([src[i], src[i + 1]]);
    let rd32 = |i: usize| u32::from_le_bytes([src[i], src[i + 1], src[i + 2], src[i + 3]]);
    match ty {
        e::UNSIGNED_BYTE => {
            for k in 0..comps {
                c[k] = if integer {
                    from_i32(i32::from(src[k]))
                } else {
                    f32::from(src[k]) / 255.0
                };
            }
        }
        e::BYTE => {
            for k in 0..comps {
                let v = src[k] as i8;
                c[k] = if integer {
                    from_i32(i32::from(v))
                } else {
                    (f32::from(v) / 127.0).max(-1.0)
                };
            }
        }
        e::UNSIGNED_SHORT => {
            for k in 0..comps {
                let v = rd16(k * 2);
                c[k] = if integer {
                    from_i32(i32::from(v))
                } else {
                    f32::from(v) / 65535.0
                };
            }
        }
        e::SHORT => {
            for k in 0..comps {
                let v = rd16(k * 2) as i16;
                c[k] = if integer {
                    from_i32(i32::from(v))
                } else {
                    (f32::from(v) / 32767.0).max(-1.0)
                };
            }
        }
        e::UNSIGNED_INT => {
            for k in 0..comps {
                let v = rd32(k * 4);
                c[k] = if integer {
                    f32::from_bits(v)
                } else {
                    (f64::from(v) / f64::from(u32::MAX)) as f32
                };
            }
        }
        e::INT => {
            for k in 0..comps {
                let v = rd32(k * 4);
                c[k] = if integer {
                    f32::from_bits(v)
                } else {
                    (f64::from(v as i32) / f64::from(i32::MAX)).max(-1.0) as f32
                };
            }
        }
        e::FLOAT => {
            for k in 0..comps {
                c[k] = f32::from_bits(rd32(k * 4));
            }
        }
        e::HALF_FLOAT | e::HALF_FLOAT_OES => {
            for k in 0..comps {
                c[k] = f16_to_f32(rd16(k * 2));
            }
        }
        e::UNSIGNED_SHORT_5_6_5 => {
            let v = rd16(0);
            c = [
                f32::from(v >> 11) / 31.0,
                f32::from((v >> 5) & 63) / 63.0,
                f32::from(v & 31) / 31.0,
                1.0,
            ];
            return (c, 0);
        }
        e::UNSIGNED_SHORT_4_4_4_4 => {
            let v = rd16(0);
            c = [
                f32::from(v >> 12) / 15.0,
                f32::from((v >> 8) & 15) / 15.0,
                f32::from((v >> 4) & 15) / 15.0,
                f32::from(v & 15) / 15.0,
            ];
            return (c, 0);
        }
        e::UNSIGNED_SHORT_5_5_5_1 => {
            let v = rd16(0);
            c = [
                f32::from(v >> 11) / 31.0,
                f32::from((v >> 6) & 31) / 31.0,
                f32::from((v >> 1) & 31) / 31.0,
                f32::from(v & 1),
            ];
            return (c, 0);
        }
        e::UNSIGNED_INT_2_10_10_10_REV => {
            let v = rd32(0);
            let parts = [v & 1023, (v >> 10) & 1023, (v >> 20) & 1023, v >> 30];
            for k in 0..4 {
                let max = if k == 3 { 3.0 } else { 1023.0 };
                c[k] = if integer {
                    f32::from_bits(parts[k])
                } else {
                    parts[k] as f32 / max
                };
            }
            return (c, 0);
        }
        e::UNSIGNED_INT_10F_11F_11F_REV => {
            let v = rd32(0);
            c = [
                f11_to_f32(v & 0x7FF, 6),
                f11_to_f32((v >> 11) & 0x7FF, 6),
                f11_to_f32(v >> 22, 5),
                1.0,
            ];
            return (c, 0);
        }
        e::UNSIGNED_INT_5_9_9_9_REV => {
            let v = rd32(0);
            let exp = (v >> 27) as i32 - 15 - 9;
            let scale = 2f32.powi(exp);
            c = [
                (v & 511) as f32 * scale,
                ((v >> 9) & 511) as f32 * scale,
                ((v >> 18) & 511) as f32 * scale,
                1.0,
            ];
            return (c, 0);
        }
        e::UNSIGNED_INT_24_8 => {
            let v = rd32(0);
            c[0] = (v >> 8) as f32 / 16_777_215.0;
            stencil = (v & 0xFF) as u8;
            return (c, stencil);
        }
        e::FLOAT_32_UNSIGNED_INT_24_8_REV => {
            c[0] = f32::from_bits(rd32(0));
            stencil = src[4];
            return (c, stencil);
        }
        _ => {}
    }
    // Expand the client format to RGBA (alpha 1 when missing).
    let one = if integer { from_i32(1) } else { 1.0 };
    let rgba = match format {
        e::RGBA | e::RGBA_INTEGER | e::SRGB_ALPHA_EXT => c,
        e::RGB | e::RGB_INTEGER | e::SRGB_EXT => [c[0], c[1], c[2], one],
        e::RG | e::RG_INTEGER => [c[0], c[1], 0.0, one],
        e::RED | e::RED_INTEGER | e::DEPTH_COMPONENT => [c[0], 0.0, 0.0, one],
        e::LUMINANCE => [c[0], c[0], c[0], 1.0],
        e::LUMINANCE_ALPHA => [c[0], c[0], c[0], c[1]],
        e::ALPHA => [0.0, 0.0, 0.0, c[0]],
        _ => c,
    };
    (rgba, stencil)
}

/// Map an RGBA colour onto the stored channels of `format` (luminance and
/// alpha formats keep their WebGL 1 semantics in RGBA storage).
#[inline]
fn to_storage(format: Format, rgba: [f32; 4]) -> [f32; 4] {
    match format.internal {
        e::LUMINANCE => [rgba[0], rgba[0], rgba[0], 1.0],
        e::LUMINANCE_ALPHA => [rgba[0], rgba[0], rgba[0], rgba[3]],
        e::ALPHA => [0.0, 0.0, 0.0, rgba[3]],
        e::RGB | e::RGB8 | e::RGB565 | e::SRGB8 | e::SRGB_EXT => [rgba[0], rgba[1], rgba[2], 1.0],
        _ => rgba,
    }
}

type WriteRow = fn(&[u8], &mut [u8]);

/// How a row of client bytes becomes a row of stored bytes, for the pairs of
/// formats that need no more than bytes.
fn row_of_bytes(format: u32, stored: Format, premultiply: bool) -> Option<WriteRow> {
    let copy: WriteRow = |from, to| to.copy_from_slice(from);
    match (format, stored.internal, stored.channels) {
        (e::RGBA, e::RGBA | e::RGBA8 | e::SRGB8_ALPHA8 | e::SRGB_ALPHA_EXT, 4) => {
            if !premultiply {
                return Some(copy);
            }
            Some(|from, to| {
                for (from, to) in from
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(to.as_chunks_mut::<4>().0)
                {
                    let alpha = u32::from(from[3]);
                    let times = |c: u8| ((u32::from(c) * alpha + 127) / 255) as u8;
                    *to = [times(from[0]), times(from[1]), times(from[2]), from[3]];
                }
            })
        }
        (e::RED, e::R8, 1) | (e::RG, e::RG8, 2) => Some(copy),
        (e::RGB, e::RGB | e::RGB8, 4) => Some(|from, to| {
            for (from, to) in from
                .as_chunks::<3>()
                .0
                .iter()
                .zip(to.as_chunks_mut::<4>().0)
            {
                *to = [from[0], from[1], from[2], 255];
            }
        }),
        (e::ALPHA, e::ALPHA, 4) => Some(|from, to| {
            for (from, to) in from.iter().zip(to.as_chunks_mut::<4>().0) {
                *to = [0, 0, 0, *from];
            }
        }),
        _ => None,
    }
}

/// Write client pixels into `image` at `(x, y, z)` (a `w×h×d` box).
/// `src` holds `format`/`type` pixels laid out per `store`. Returns false
/// when `src` is too short.
#[allow(clippy::too_many_arguments)]
pub fn unpack_into(
    image: &mut Image,
    region: [u32; 6],
    src: &[u8],
    format: u32,
    ty: u32,
    store: &Store,
    flags: UploadFlags,
) -> bool {
    let [x0, y0, z0, w, h, d] = region;
    let Some(bpp) = pixel_bytes(format, ty) else {
        return false;
    };
    if w == 0 || h == 0 || d == 0 {
        return true;
    }
    if src.len() < store.required(w, h, d, bpp) {
        return false;
    }
    let (row_stride, image_stride) = store.strides(w, h, bpp);
    let base = store.skip_images as usize * image_stride
        + store.skip_rows as usize * row_stride
        + store.skip_pixels as usize * bpp;
    let fmt = image.format;
    let integer = fmt.is_integer();
    let channels = fmt.channels as usize;
    let quick = match image.data {
        Texels::U8(_) if ty == e::UNSIGNED_BYTE && !flags.unpremultiply => {
            row_of_bytes(format, fmt, flags.premultiply)
        }
        _ => None,
    };
    for z in 0..d {
        for row in 0..h {
            let src_row = if flags.flip_y { h - 1 - row } else { row };
            let s_at = base + z as usize * image_stride + src_row as usize * row_stride;
            let ty_ = y0 + row;
            let tz = z0 + z;
            if ty_ >= image.h || tz >= image.d {
                continue;
            }
            let d_texel = (tz as usize * image.h as usize + ty_ as usize) * image.w as usize;
            if let Some(write) = quick {
                let cols = w.min(image.w.saturating_sub(x0)) as usize;
                if let Texels::U8(bytes) = &mut image.data {
                    let dst = (d_texel + x0 as usize) * channels;
                    if let (Some(s), Some(dd)) = (
                        src.get(s_at..s_at + cols * bpp),
                        bytes.get_mut(dst..dst + cols * channels),
                    ) {
                        write(s, dd);
                    }
                }
                continue;
            }
            for col in 0..w {
                let tx = x0 + col;
                if tx >= image.w {
                    break;
                }
                let at = s_at + col as usize * bpp;
                let Some(px) = src.get(at..at + bpp) else {
                    continue;
                };
                let (mut rgba, stencil) = decode_pixel(px, format, ty, integer);
                if flags.premultiply {
                    for k in 0..3 {
                        rgba[k] *= rgba[3];
                    }
                } else if flags.unpremultiply && rgba[3] > 0.0 && rgba[3] < 1.0 {
                    for k in 0..3 {
                        rgba[k] = (rgba[k] / rgba[3]).min(1.0);
                    }
                } else if flags.unpremultiply && rgba[3] == 0.0 {
                    rgba[0] = 0.0;
                    rgba[1] = 0.0;
                    rgba[2] = 0.0;
                }
                let texel = d_texel + tx as usize;
                let value = to_storage(fmt, rgba);
                // Store already-encoded sRGB bytes unchanged.
                store_into(
                    &mut image.data,
                    fmt,
                    texel * channels,
                    value,
                    [true; 4],
                    false,
                );
                if fmt.has_stencil()
                    && let Some(s) = image.stencil.get_mut(texel)
                {
                    *s = stencil;
                }
            }
        }
    }
    true
}

/// Encode one RGBA texel into client `format`/`type` bytes.
fn encode_pixel(out: &mut [u8], rgba: [f32; 4], format: u32, ty: u32) {
    let comps: &[usize] = match format {
        e::RGBA | e::RGBA_INTEGER => &[0, 1, 2, 3],
        e::RGB | e::RGB_INTEGER => &[0, 1, 2],
        e::RG | e::RG_INTEGER => &[0, 1],
        e::RED | e::RED_INTEGER | e::LUMINANCE => &[0],
        e::ALPHA => &[3],
        e::LUMINANCE_ALPHA => &[0, 3],
        _ => &[0, 1, 2, 3],
    };
    if matches!(
        format,
        e::RGBA_INTEGER | e::RGB_INTEGER | e::RG_INTEGER | e::RED_INTEGER
    ) {
        for (i, &k) in comps.iter().enumerate() {
            let v = rgba[k].to_bits().to_le_bytes();
            let size = out.len() / comps.len();
            out[i * size..(i + 1) * size].copy_from_slice(&v[..size]);
        }
        return;
    }
    let unorm = |v: f32, max: f32| (v.clamp(0.0, 1.0) * max).round();
    match ty {
        e::UNSIGNED_BYTE => {
            for (i, &k) in comps.iter().enumerate() {
                out[i] = unorm(rgba[k], 255.0) as u8;
            }
        }
        e::BYTE => {
            for (i, &k) in comps.iter().enumerate() {
                out[i] = ((rgba[k].clamp(-1.0, 1.0) * 127.0).round() as i8) as u8;
            }
        }
        e::FLOAT => {
            for (i, &k) in comps.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&rgba[k].to_le_bytes());
            }
        }
        e::HALF_FLOAT | e::HALF_FLOAT_OES => {
            for (i, &k) in comps.iter().enumerate() {
                out[i * 2..i * 2 + 2].copy_from_slice(&f32_to_f16(rgba[k]).to_le_bytes());
            }
        }
        e::INT => {
            for (i, &k) in comps.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&(rgba[k] as i32).to_le_bytes());
            }
        }
        e::UNSIGNED_INT => {
            for (i, &k) in comps.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&(rgba[k] as i64 as u32).to_le_bytes());
            }
        }
        e::SHORT => {
            for (i, &k) in comps.iter().enumerate() {
                out[i * 2..i * 2 + 2].copy_from_slice(&(rgba[k] as i16).to_le_bytes());
            }
        }
        e::UNSIGNED_SHORT => {
            for (i, &k) in comps.iter().enumerate() {
                out[i * 2..i * 2 + 2].copy_from_slice(&(rgba[k] as i64 as u16).to_le_bytes());
            }
        }
        e::UNSIGNED_SHORT_5_6_5 => {
            let v = ((unorm(rgba[0], 31.0) as u16) << 11)
                | ((unorm(rgba[1], 63.0) as u16) << 5)
                | unorm(rgba[2], 31.0) as u16;
            out[..2].copy_from_slice(&v.to_le_bytes());
        }
        e::UNSIGNED_SHORT_4_4_4_4 => {
            let v = ((unorm(rgba[0], 15.0) as u16) << 12)
                | ((unorm(rgba[1], 15.0) as u16) << 8)
                | ((unorm(rgba[2], 15.0) as u16) << 4)
                | unorm(rgba[3], 15.0) as u16;
            out[..2].copy_from_slice(&v.to_le_bytes());
        }
        e::UNSIGNED_SHORT_5_5_5_1 => {
            let v = ((unorm(rgba[0], 31.0) as u16) << 11)
                | ((unorm(rgba[1], 31.0) as u16) << 6)
                | ((unorm(rgba[2], 31.0) as u16) << 1)
                | unorm(rgba[3], 1.0) as u16;
            out[..2].copy_from_slice(&v.to_le_bytes());
        }
        e::UNSIGNED_INT_2_10_10_10_REV => {
            let v = (unorm(rgba[0], 1023.0) as u32)
                | ((unorm(rgba[1], 1023.0) as u32) << 10)
                | ((unorm(rgba[2], 1023.0) as u32) << 20)
                | ((unorm(rgba[3], 3.0) as u32) << 30);
            out[..4].copy_from_slice(&v.to_le_bytes());
        }
        _ => {}
    }
}

/// Pack a `w×h` block of RGBA texels (supplied by `fetch(col, row)`, row 0
/// = bottom) into client memory per `store`.
pub fn pack(
    w: u32,
    h: u32,
    format: u32,
    ty: u32,
    store: &Store,
    mut fetch: impl FnMut(u32, u32) -> [f32; 4],
) -> Option<Vec<u8>> {
    let bpp = pixel_bytes(format, ty)?;
    let (row_stride, _) = store.strides(w, h, bpp);
    let start = store.skip_rows as usize * row_stride + store.skip_pixels as usize * bpp;
    let total = if w == 0 || h == 0 {
        0
    } else {
        start + (h as usize - 1) * row_stride + w as usize * bpp
    };
    if total > MAX_PACKED {
        return None;
    }
    let mut out = vec![0u8; total];
    for row in 0..h {
        for col in 0..w {
            let at = start + row as usize * row_stride + col as usize * bpp;
            encode_pixel(&mut out[at..at + bpp], fetch(col, row), format, ty);
        }
    }
    Some(out)
}

/// Fill levels `base+1..` of a mip chain by 2×2(×2) box filtering until
/// 1×1, keeping at most `max_levels` levels in total.
pub fn generate_mipmaps(
    levels: &mut Vec<std::sync::Arc<Image>>,
    base: usize,
    is_3d: bool,
    max_levels: usize,
) {
    let Some(first) = levels.get(base).cloned() else {
        return;
    };
    let mut prev = first;
    let mut level = base + 1;
    while (prev.w > 1 || prev.h > 1 || (is_3d && prev.d > 1)) && level < max_levels {
        let w = (prev.w / 2).max(1);
        let h = (prev.h / 2).max(1);
        let d = if is_3d { (prev.d / 2).max(1) } else { prev.d };
        let Some(mut next) = Image::new(prev.format, w, h, d) else {
            break;
        };
        for z in 0..d {
            for y in 0..h {
                for x in 0..w {
                    let mut sum = [0.0f32; 4];
                    let mut n = 0.0;
                    let zs: &[u32] = if is_3d && prev.d > 1 {
                        &[z * 2, z * 2 + 1]
                    } else {
                        &[z]
                    };
                    for &sz in zs {
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let sx = (x * 2 + dx).min(prev.w - 1);
                                let sy = (y * 2 + dy).min(prev.h - 1);
                                let sz = if is_3d { sz.min(prev.d - 1) } else { sz };
                                let t = prev.texel(sx, sy, sz);
                                for k in 0..4 {
                                    sum[k] += t[k];
                                }
                                n += 1.0;
                            }
                        }
                    }
                    let i = (z as usize * h as usize + y as usize) * w as usize + x as usize;
                    next.store(i, sum.map(|v| v / n), [true; 4]);
                }
            }
        }
        let next = std::sync::Arc::new(next);
        if levels.len() <= level {
            levels.push(next.clone());
        } else {
            levels[level] = next.clone();
        }
        prev = next;
        level += 1;
    }
}

/// Texture dimensionality as the shader sees it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Dim {
    D2,
    D3,
    Cube,
    Array,
}

impl Dim {
    pub fn index(self) -> usize {
        match self {
            Dim::D2 => 0,
            Dim::D3 => 1,
            Dim::Cube => 2,
            Dim::Array => 3,
        }
    }
}

/// Lookups of an anisotropic filter. Pages usually ask for the maximum
/// (16); a few keep most of the detail for a quarter of the time.
pub const MAX_TAPS: f32 = 4.0;

/// A complete texture bound for sampling, with the sampler state in effect.
#[derive(Clone)]
pub struct Sampler<'a> {
    /// Levels from the base level on (already checked for completeness).
    pub levels: Vec<&'a Image>,
    pub dim: Dim,
    pub min_filter: u32,
    pub mag_filter: u32,
    pub wrap: [u32; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    pub max_anisotropy: f32,
    /// Depth comparison function (`COMPARE_REF_TO_TEXTURE`).
    pub compare: Option<u32>,
}

#[inline]
pub fn wrap_coord(x: i32, size: i32, mode: u32) -> i32 {
    if size <= 1 {
        return 0;
    }
    match mode {
        e::REPEAT => x.rem_euclid(size),
        e::MIRRORED_REPEAT => {
            let m = x.rem_euclid(size * 2);
            if m < size { m } else { size * 2 - 1 - m }
        }
        _ => x.clamp(0, size - 1),
    }
}

/// Cube map face and face coordinates for a direction (GL table 3.21).
pub fn cube_face(x: f32, y: f32, z: f32) -> (u32, f32, f32) {
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let (face, sc, tc, ma) = if ax >= ay && ax >= az {
        if x >= 0.0 {
            (0, -z, -y, ax)
        } else {
            (1, z, -y, ax)
        }
    } else if ay >= az {
        if y >= 0.0 {
            (2, x, z, ay)
        } else {
            (3, x, -z, ay)
        }
    } else if z >= 0.0 {
        (4, x, -y, az)
    } else {
        (5, -x, -y, az)
    };
    if ma == 0.0 {
        return (face, 0.5, 0.5);
    }
    (face, (sc / ma + 1.0) * 0.5, (tc / ma + 1.0) * 0.5)
}

/// The direction of face coordinates (-1…1, and a little beyond) on a cube
/// map face: the inverse of [`cube_face`].
fn cube_direction(face: u32, u: f32, v: f32) -> [f32; 3] {
    match face {
        0 => [1.0, -v, -u],
        1 => [-1.0, -v, u],
        2 => [u, 1.0, v],
        3 => [u, -1.0, -v],
        4 => [u, -v, 1.0],
        _ => [-u, -v, -1.0],
    }
}

/// Texel `(x, y)` of a cube map face, where `x` and `y` may lie one texel
/// outside: filters read across edges, and at a corner, where only three
/// texels meet, their mean.
fn cube_texel(img: &Image, face: u32, x: i32, y: i32) -> [f32; 4] {
    let size = img.w as i32;
    let inside = |v: i32| (0..size).contains(&v);
    let clamp = |v: i32| v.clamp(0, size - 1);
    match (inside(x), inside(y)) {
        (true, true) => img.texel(x as u32, y as u32, face),
        (false, false) => {
            let own = img.texel(clamp(x) as u32, clamp(y) as u32, face);
            let a = cube_texel(img, face, x, clamp(y));
            let b = cube_texel(img, face, clamp(x), y);
            std::array::from_fn(|k| (own[k] + a[k] + b[k]) / 3.0)
        }
        _ => {
            let at = |v: i32| (v as f32 * 2.0 + 1.0) / size as f32 - 1.0;
            let [dx, dy, dz] = cube_direction(face, at(x), at(y));
            let (face, s, t) = cube_face(dx, dy, dz);
            let to = |v: f32| clamp((v * size as f32) as i32) as u32;
            img.texel(to(s), to(t), face)
        }
    }
}

fn compare(func: u32, reference: f32, value: f32) -> f32 {
    let pass = match func {
        e::LEQUAL => reference <= value,
        e::GEQUAL => reference >= value,
        e::LESS => reference < value,
        e::GREATER => reference > value,
        e::EQUAL => reference == value,
        e::NOTEQUAL => reference != value,
        e::ALWAYS => true,
        _ => false,
    };
    if pass { 1.0 } else { 0.0 }
}

impl Sampler<'_> {
    /// Base level size (`textureSize` at `lod`).
    pub fn size(&self, lod: i32) -> [i32; 3] {
        let Some(img) = self.levels.get(lod.max(0) as usize) else {
            return [0, 0, 0];
        };
        [img.w as i32, img.h as i32, img.d as i32]
    }

    /// LOD from screen-space texture-coordinate derivatives (normalized
    /// coordinates; `dims` coordinate components).
    pub fn lod_from_grad(&self, dx: [f32; 3], dy: [f32; 3], dims: usize) -> f32 {
        let Some(base) = self.levels.first() else {
            return 0.0;
        };
        let size = [base.w as f32, base.h as f32, base.d as f32];
        let n = dims.min(if self.dim == Dim::D3 { 3 } else { 2 });
        let (mut lx, mut ly) = (0.0f32, 0.0f32);
        for k in 0..n {
            lx += (dx[k] * size[k]).powi(2);
            ly += (dy[k] * size[k]).powi(2);
        }
        let rho = lx.max(ly).sqrt();
        if rho <= 0.0 || !rho.is_finite() {
            return if rho.is_finite() { -1000.0 } else { 1000.0 };
        }
        rho.log2()
    }

    pub fn mipmapped(&self) -> bool {
        matches!(
            self.min_filter,
            e::NEAREST_MIPMAP_NEAREST
                | e::LINEAR_MIPMAP_NEAREST
                | e::NEAREST_MIPMAP_LINEAR
                | e::LINEAR_MIPMAP_LINEAR
        )
    }

    /// Whether lookups follow long pixel footprints with several taps.
    pub fn anisotropic(&self) -> bool {
        self.max_anisotropy > 1.0
            && self.mipmapped()
            && self.levels.len() > 1
            && matches!(self.dim, Dim::D2 | Dim::Array)
    }

    /// Whether implicit-LOD sampling of this texture depends on derivatives.
    pub fn needs_lod(&self) -> bool {
        self.mipmapped() && self.levels.len() > 1 || self.min_filter != self.mag_filter
    }

    /// Sample at `coord` (2D: s,t; array: s,t,layer; 3D: s,t,r; cube:
    /// direction) with level of detail `lod`.
    pub fn sample(&self, coord: [f32; 4], lod: f32, offset: [i32; 3]) -> [f32; 4] {
        let lod = lod.clamp(self.min_lod, self.max_lod);
        let (level_a, level_b, t, linear) = self.select(lod);
        let a = self.sample_level(level_a, coord, linear, offset);
        if t <= 0.0 || level_b == level_a {
            return a;
        }
        let b = self.sample_level(level_b, coord, linear, offset);
        let mut out = [0.0; 4];
        for k in 0..4 {
            out[k] = a[k] + (b[k] - a[k]) * t;
        }
        out
    }

    /// Depth comparison sample (shadow samplers): fraction of passing
    /// texels in the filter footprint.
    pub fn sample_compare(&self, coord: [f32; 4], reference: f32, lod: f32) -> f32 {
        let func = self.compare.unwrap_or(e::LEQUAL);
        let lod = lod.clamp(self.min_lod, self.max_lod);
        let (level, _, _, linear) = self.select(lod);
        let Some(img) = self.levels.get(level).copied() else {
            return 0.0;
        };
        let reference = reference.clamp(0.0, 1.0);
        let (layer, s, t) = self.face_layer(img, coord);
        let x = s * img.w as f32 - 0.5;
        let y = t * img.h as f32 - 0.5;
        if !linear {
            let (xi, yi) = (
                wrap_coord(x.round() as i32, img.w as i32, self.wrap[0]),
                wrap_coord(y.round() as i32, img.h as i32, self.wrap[1]),
            );
            return compare(func, reference, img.texel(xi as u32, yi as u32, layer)[0]);
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let mut taps = [0.0f32; 4];
        for (i, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
            let (xi, yi) = (x0 as i32 + dx, y0 as i32 + dy);
            let depth = if self.dim == Dim::Cube {
                cube_texel(img, layer, xi, yi)[0]
            } else {
                let xi = wrap_coord(xi, img.w as i32, self.wrap[0]);
                let yi = wrap_coord(yi, img.h as i32, self.wrap[1]);
                img.texel(xi as u32, yi as u32, layer)[0]
            };
            taps[i] = compare(func, reference, depth);
        }
        let top = taps[0] + (taps[1] - taps[0]) * fx;
        let bottom = taps[2] + (taps[3] - taps[2]) * fx;
        top + (bottom - top) * fy
    }

    /// Exact texel (`texelFetch`); out of range reads (0, 0, 0, 0).
    pub fn fetch(&self, p: [i32; 3], lod: i32) -> [f32; 4] {
        let Some(img) = self.levels.get(lod.max(0) as usize).copied() else {
            return [0.0; 4];
        };
        if lod < 0
            || p[0] < 0
            || p[1] < 0
            || p[0] >= img.w as i32
            || p[1] >= img.h as i32
            || (matches!(self.dim, Dim::D3 | Dim::Array) && (p[2] < 0 || p[2] >= img.d as i32))
        {
            return [0.0; 4];
        }
        let z = if matches!(self.dim, Dim::D3 | Dim::Array) {
            p[2] as u32
        } else {
            0
        };
        img.texel(p[0] as u32, p[1] as u32, z)
    }

    /// Levels to read and the blend between them for `lod`.
    pub fn select(&self, lod: f32) -> (usize, usize, f32, bool) {
        let last = self.levels.len().saturating_sub(1);
        if lod <= 0.0 {
            return (0, 0, 0.0, self.mag_filter == e::LINEAR);
        }
        match self.min_filter {
            e::NEAREST => (0, 0, 0.0, false),
            e::LINEAR => (0, 0, 0.0, true),
            e::NEAREST_MIPMAP_NEAREST | e::LINEAR_MIPMAP_NEAREST => {
                let level = ((lod + 0.5).ceil() as usize).saturating_sub(1).min(last);
                (
                    level,
                    level,
                    0.0,
                    self.min_filter == e::LINEAR_MIPMAP_NEAREST,
                )
            }
            _ => {
                let linear = self.min_filter == e::LINEAR_MIPMAP_LINEAR;
                let a = (lod.floor() as usize).min(last);
                let b = (a + 1).min(last);
                (a, b, lod - lod.floor(), linear)
            }
        }
    }

    /// Image layer (face/array layer) and 2D coordinates of a lookup.
    fn face_layer(&self, img: &Image, coord: [f32; 4]) -> (u32, f32, f32) {
        match self.dim {
            Dim::Cube => {
                let (face, s, t) = cube_face(coord[0], coord[1], coord[2]);
                (face, s, t)
            }
            Dim::Array => {
                let layer = (coord[2] + 0.5).floor().clamp(0.0, img.d as f32 - 1.0) as u32;
                (layer, coord[0], coord[1])
            }
            _ => (0, coord[0], coord[1]),
        }
    }

    pub fn sample_level(
        &self,
        level: usize,
        coord: [f32; 4],
        linear: bool,
        offset: [i32; 3],
    ) -> [f32; 4] {
        let Some(img) = self.levels.get(level).copied() else {
            return [0.0, 0.0, 0.0, 1.0];
        };
        if img.w == 0 || img.h == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let fix = |v: f32| if v.is_finite() { v } else { 0.0 };
        let wrap = if self.dim == Dim::Cube {
            [e::CLAMP_TO_EDGE; 3]
        } else {
            self.wrap
        };
        let (layer, s, t) = self.face_layer(img, coord);
        let x = fix(s) * img.w as f32 - 0.5 + offset[0] as f32;
        let y = fix(t) * img.h as f32 - 0.5 + offset[1] as f32;
        if self.dim == Dim::D3 {
            let z = fix(coord[2]) * img.d as f32 - 0.5 + offset[2] as f32;
            if !linear {
                let xi = wrap_coord(x.round() as i32, img.w as i32, wrap[0]);
                let yi = wrap_coord(y.round() as i32, img.h as i32, wrap[1]);
                let zi = wrap_coord(z.round() as i32, img.d as i32, wrap[2]);
                return img.texel(xi as u32, yi as u32, zi as u32);
            }
            let z0 = z.floor();
            let fz = z - z0;
            let za = wrap_coord(z0 as i32, img.d as i32, wrap[2]) as u32;
            let zb = wrap_coord(z0 as i32 + 1, img.d as i32, wrap[2]) as u32;
            let a = bilinear(img, x, y, za, wrap);
            let b = bilinear(img, x, y, zb, wrap);
            let mut out = [0.0; 4];
            for k in 0..4 {
                out[k] = a[k] + (b[k] - a[k]) * fz;
            }
            return out;
        }
        if linear && self.dim == Dim::Cube {
            return mix_taps(x, y, |x, y| cube_texel(img, layer, x, y));
        }
        if !linear {
            // Nearest: floor of the texel-space coordinate.
            let xi = wrap_coord((x + 0.5).floor() as i32, img.w as i32, wrap[0]);
            let yi = wrap_coord((y + 0.5).floor() as i32, img.h as i32, wrap[1]);
            return img.texel(xi as u32, yi as u32, layer);
        }
        bilinear(img, x, y, layer, wrap)
    }
}

#[inline]
fn bilinear(img: &Image, x: f32, y: f32, z: u32, wrap: [u32; 3]) -> [f32; 4] {
    mix_taps(x, y, |x, y| {
        let x = wrap_coord(x, img.w as i32, wrap[0]);
        let y = wrap_coord(y, img.h as i32, wrap[1]);
        img.texel(x as u32, y as u32, z)
    })
}

/// Interpolate the four texels around `(x, y)` (in units of texels, whole
/// numbers at texel centres).
#[inline]
fn mix_taps(x: f32, y: f32, tap: impl Fn(i32, i32) -> [f32; 4]) -> [f32; 4] {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let (xi, yi) = (x0 as i32, y0 as i32);
    let c00 = tap(xi, yi);
    let c10 = tap(xi + 1, yi);
    let c01 = tap(xi, yi + 1);
    let c11 = tap(xi + 1, yi + 1);
    let mut out = [0.0f32; 4];
    for k in 0..4 {
        let a = c00[k] + (c10[k] - c00[k]) * fx;
        let b = c01[k] + (c11[k] - c01[k]) * fx;
        out[k] = a + (b - a) * fy;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_are_multiplied_as_floats_are() {
        let write = row_of_bytes(e::RGBA, info(e::RGBA8).unwrap(), true).unwrap();
        for alpha in 0..=255u8 {
            for c in 0..=255u8 {
                let mut out = [0; 4];
                write(&[c, 0, 255, alpha], &mut out);
                let exact = f32::from(c) / 255.0 * (f32::from(alpha) / 255.0);
                assert_eq!(out, [(exact * 255.0).round() as u8, 0, alpha, alpha]);
            }
        }
    }
}
