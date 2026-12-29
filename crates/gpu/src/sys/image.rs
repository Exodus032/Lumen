//! Textures on the card and the views shaders and targets see them through.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Result;

use super::device::{cast, some};
use crate::command::{Format, Picture, Shape};

/// Longest side, and most layers.
const MAX_SIDE: u32 = 16_384;
const MAX_LAYERS: u32 = 2048;
/// All layers of a volume.
const ALL_SLICES: u32 = u32::MAX - 1;

/// How a format is called: the memory, as a target, as a texture.
fn names(format: Format) -> [DXGI_FORMAT; 3] {
    let all = |f| [f; 3];
    match format {
        Format::R8 => all(DXGI_FORMAT_R8_UNORM),
        Format::Rg8 => all(DXGI_FORMAT_R8G8_UNORM),
        Format::Rgba8 => [
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM,
        ],
        Format::Srgba8 => [
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        ],
        Format::R8Snorm => all(DXGI_FORMAT_R8_SNORM),
        Format::Rg8Snorm => all(DXGI_FORMAT_R8G8_SNORM),
        Format::Rgba8Snorm => all(DXGI_FORMAT_R8G8B8A8_SNORM),
        Format::Rgb10A2 => all(DXGI_FORMAT_R10G10B10A2_UNORM),
        Format::R16F => all(DXGI_FORMAT_R16_FLOAT),
        Format::Rg16F => all(DXGI_FORMAT_R16G16_FLOAT),
        Format::Rgba16F => all(DXGI_FORMAT_R16G16B16A16_FLOAT),
        Format::R32F => all(DXGI_FORMAT_R32_FLOAT),
        Format::Rg32F => all(DXGI_FORMAT_R32G32_FLOAT),
        Format::Rgba32F => all(DXGI_FORMAT_R32G32B32A32_FLOAT),
        Format::R11G11B10F => all(DXGI_FORMAT_R11G11B10_FLOAT),
        Format::R8I => all(DXGI_FORMAT_R8_SINT),
        Format::Rg8I => all(DXGI_FORMAT_R8G8_SINT),
        Format::Rgba8I => all(DXGI_FORMAT_R8G8B8A8_SINT),
        Format::R16I => all(DXGI_FORMAT_R16_SINT),
        Format::Rg16I => all(DXGI_FORMAT_R16G16_SINT),
        Format::Rgba16I => all(DXGI_FORMAT_R16G16B16A16_SINT),
        Format::R32I => all(DXGI_FORMAT_R32_SINT),
        Format::Rg32I => all(DXGI_FORMAT_R32G32_SINT),
        Format::Rgba32I => all(DXGI_FORMAT_R32G32B32A32_SINT),
        Format::R8U => all(DXGI_FORMAT_R8_UINT),
        Format::Rg8U => all(DXGI_FORMAT_R8G8_UINT),
        Format::Rgba8U => all(DXGI_FORMAT_R8G8B8A8_UINT),
        Format::R16U => all(DXGI_FORMAT_R16_UINT),
        Format::Rg16U => all(DXGI_FORMAT_R16G16_UINT),
        Format::Rgba16U => all(DXGI_FORMAT_R16G16B16A16_UINT),
        Format::R32U => all(DXGI_FORMAT_R32_UINT),
        Format::Rg32U => all(DXGI_FORMAT_R32G32_UINT),
        Format::Rgba32U => all(DXGI_FORMAT_R32G32B32A32_UINT),
        Format::Rgb10A2U => all(DXGI_FORMAT_R10G10B10A2_UINT),
        Format::D16 => [
            DXGI_FORMAT_R16_TYPELESS,
            DXGI_FORMAT_D16_UNORM,
            DXGI_FORMAT_R16_UNORM,
        ],
        Format::D24S8 => [
            DXGI_FORMAT_R24G8_TYPELESS,
            DXGI_FORMAT_D24_UNORM_S8_UINT,
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        ],
        Format::D32F => [
            DXGI_FORMAT_R32_TYPELESS,
            DXGI_FORMAT_D32_FLOAT,
            DXGI_FORMAT_R32_FLOAT,
        ],
        Format::D32FS8 => [
            DXGI_FORMAT_R32G8X24_TYPELESS,
            DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        ],
    }
}

pub fn target_format(format: Format) -> DXGI_FORMAT {
    names(format)[1]
}

/// How a shader sees an image.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Look {
    /// As the page's shaders do; `true`: a cube map as its six faces.
    Whole(bool),
    /// A level's layers, for our own shaders; `true`: the bytes of an sRGB
    /// image as they are.
    Layers(bool),
    /// The stencils of a level's layers.
    Stencils,
}

/// A texture with its mip levels.
pub struct Memory {
    pub resource: ID3D11Resource,
    /// Of the first level.
    pub picture: Picture,
    pub levels: u32,
    /// The card can make the levels from the first.
    pub own_mips: bool,
    targets: RefCell<HashMap<(u32, u32), ID3D11RenderTargetView>>,
    depths: RefCell<HashMap<(u32, u32), ID3D11DepthStencilView>>,
    looks: RefCell<HashMap<(u32, u32, Look), ID3D11ShaderResourceView>>,
}

/// The size of mip `level`.
pub fn level_size(picture: &Picture, level: u32) -> [u32; 3] {
    let [w, h, d] = picture.size;
    let half = |v: u32| (v >> level).max(1);
    let d = if picture.shape == Shape::Volume {
        half(d)
    } else {
        d
    };
    [half(w), half(h), d]
}

/// The most samples up to `wanted` the card has for a format.
pub fn samples(device: &ID3D11Device, format: Format, wanted: u32) -> u32 {
    let mut n = wanted.clamp(1, 8).next_power_of_two();
    while n > 1 {
        // SAFETY: a plain question.
        let levels = unsafe { device.CheckMultisampleQualityLevels(names(format)[1], n) };
        if levels.is_ok_and(|levels| levels > 0) {
            return n;
        }
        n /= 2;
    }
    1
}

impl Memory {
    pub fn new(device: &ID3D11Device, picture: Picture, levels: u32) -> Result<Memory> {
        let [w, h, d] = picture.size;
        let volume = picture.shape == Shape::Volume;
        let known = (1..=MAX_SIDE).contains(&w)
            && (1..=MAX_SIDE).contains(&h)
            && (1..=MAX_LAYERS).contains(&d)
            && (1..=15).contains(&levels)
            && (picture.shape != Shape::Cube || d == 6 && w == h)
            && (picture.shape != Shape::Flat || d == 1)
            && (picture.samples == 1 || levels == 1 && d == 1);
        if !known {
            return Err(E_INVALIDARG.into());
        }
        let depth = picture.format.is_depth();
        let bind = if depth {
            D3D11_BIND_DEPTH_STENCIL
        } else {
            D3D11_BIND_RENDER_TARGET
        };
        let binds = (bind.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
        let plain = !depth && picture.format.scalar() == 0 && picture.samples == 1;
        let formats = names(picture.format);
        // SAFETY: a plain question.
        let support = unsafe { device.CheckFormatSupport(formats[2]) }.unwrap_or(0);
        let own_mips =
            plain && levels > 1 && support & D3D11_FORMAT_SUPPORT_MIP_AUTOGEN.0 as u32 != 0;
        let mut misc = if own_mips {
            D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32
        } else {
            0
        };
        if picture.shape == Shape::Cube {
            misc |= D3D11_RESOURCE_MISC_TEXTURECUBE.0 as u32;
        }
        let format = formats[0];
        // SAFETY: complete descriptions and valid out-pointers.
        let resource = unsafe {
            if volume {
                let desc = D3D11_TEXTURE3D_DESC {
                    Width: w,
                    Height: h,
                    Depth: d,
                    MipLevels: levels,
                    Format: format,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: binds,
                    CPUAccessFlags: 0,
                    MiscFlags: misc,
                };
                let mut made = None;
                device.CreateTexture3D(&desc, None, Some(&mut made))?;
                cast(&some(made)?)?
            } else {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: levels,
                    ArraySize: d,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: samples(device, picture.format, picture.samples),
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: binds,
                    CPUAccessFlags: 0,
                    MiscFlags: misc,
                };
                let mut made = None;
                device.CreateTexture2D(&desc, None, Some(&mut made))?;
                cast(&some(made)?)?
            }
        };
        Ok(Memory {
            resource,
            picture,
            levels,
            own_mips,
            targets: RefCell::default(),
            depths: RefCell::default(),
            looks: RefCell::default(),
        })
    }

    /// About how much memory it is.
    pub fn bytes(&self) -> u64 {
        let [w, h, d] = self.picture.size.map(u64::from);
        let first = w * h * d * self.picture.format.bytes() as u64;
        let levels = if self.levels > 1 { first / 3 } else { 0 };
        (first + levels) * u64::from(self.picture.samples)
    }

    /// What was in this memory before is nobody's business.
    pub fn clear(&self, device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<()> {
        for level in 0..self.levels {
            // (An Intel driver leaves texels in the depths of a volume that is
            // cleared slice by slice.)
            let layers = match self.picture.shape {
                Shape::Volume => ALL_SLICES..ALL_SLICES + 1,
                _ => 0..self.picture.size[2],
            };
            for layer in layers {
                // SAFETY: views of this device.
                unsafe {
                    if self.picture.format.is_depth() {
                        let both = D3D11_CLEAR_DEPTH.0 | D3D11_CLEAR_STENCIL.0;
                        let view = self.depth(device, level, layer)?;
                        context.ClearDepthStencilView(&view, both, 0.0, 0);
                    } else {
                        let view = self.target(device, level, layer)?;
                        let alpha = f32::from(u8::from(self.picture.opaque));
                        context.ClearRenderTargetView(&view, &[0.0, 0.0, 0.0, alpha]);
                    }
                }
            }
        }
        Ok(())
    }

    /// The index of a level of a layer.
    pub fn part(&self, level: u32, layer: u32) -> u32 {
        if self.picture.shape == Shape::Volume {
            level
        } else {
            level + layer * self.levels
        }
    }

    /// `layer`: also [`ALL_SLICES`].
    pub fn target(
        &self,
        device: &ID3D11Device,
        level: u32,
        layer: u32,
    ) -> Result<ID3D11RenderTargetView> {
        if let Some(view) = self.targets.borrow().get(&(level, layer)) {
            return Ok(view.clone());
        }
        let mut desc = D3D11_RENDER_TARGET_VIEW_DESC {
            Format: names(self.picture.format)[1],
            ..Default::default()
        };
        if self.picture.shape == Shape::Volume {
            desc.ViewDimension = D3D11_RTV_DIMENSION_TEXTURE3D;
            desc.Anonymous.Texture3D = D3D11_TEX3D_RTV {
                MipSlice: level,
                FirstWSlice: if layer == ALL_SLICES { 0 } else { layer },
                WSize: if layer == ALL_SLICES { u32::MAX } else { 1 },
            };
        } else if self.picture.samples > 1 {
            desc.ViewDimension = D3D11_RTV_DIMENSION_TEXTURE2DMS;
        } else {
            desc.ViewDimension = D3D11_RTV_DIMENSION_TEXTURE2DARRAY;
            desc.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_RTV {
                MipSlice: level,
                FirstArraySlice: layer,
                ArraySize: 1,
            };
        }
        let mut made = None;
        // SAFETY: a complete description and a valid out-pointer.
        unsafe { device.CreateRenderTargetView(&self.resource, Some(&desc), Some(&mut made))? };
        let view = some(made)?;
        self.targets
            .borrow_mut()
            .insert((level, layer), view.clone());
        Ok(view)
    }

    pub fn depth(
        &self,
        device: &ID3D11Device,
        level: u32,
        layer: u32,
    ) -> Result<ID3D11DepthStencilView> {
        if let Some(view) = self.depths.borrow().get(&(level, layer)) {
            return Ok(view.clone());
        }
        let mut desc = D3D11_DEPTH_STENCIL_VIEW_DESC {
            Format: names(self.picture.format)[1],
            ..Default::default()
        };
        if self.picture.samples > 1 {
            desc.ViewDimension = D3D11_DSV_DIMENSION_TEXTURE2DMS;
        } else {
            desc.ViewDimension = D3D11_DSV_DIMENSION_TEXTURE2DARRAY;
            desc.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_DSV {
                MipSlice: level,
                FirstArraySlice: layer,
                ArraySize: 1,
            };
        }
        let mut made = None;
        // SAFETY: as above.
        unsafe { device.CreateDepthStencilView(&self.resource, Some(&desc), Some(&mut made))? };
        let view = some(made)?;
        self.depths
            .borrow_mut()
            .insert((level, layer), view.clone());
        Ok(view)
    }

    /// `count` levels from `first` on.
    pub fn look(
        &self,
        device: &ID3D11Device,
        first: u32,
        count: u32,
        look: Look,
    ) -> Result<ID3D11ShaderResourceView> {
        let key = (first, count, look);
        if let Some(view) = self.looks.borrow().get(&key) {
            return Ok(view.clone());
        }
        let raw = look == Look::Layers(true) && self.picture.format == Format::Srgba8;
        let format = if raw {
            Format::Rgba8
        } else {
            self.picture.format
        };
        let layers = self.picture.size[2];
        let mut desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: match (look, format) {
                (Look::Stencils, Format::D24S8) => DXGI_FORMAT_X24_TYPELESS_G8_UINT,
                (Look::Stencils, _) => DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
                _ => names(format)[2],
            },
            ..Default::default()
        };
        match (self.picture.shape, look) {
            (Shape::Volume, _) => {
                desc.ViewDimension = D3D_SRV_DIMENSION_TEXTURE3D;
                desc.Anonymous.Texture3D = D3D11_TEX3D_SRV {
                    MostDetailedMip: first,
                    MipLevels: count,
                };
            }
            _ if self.picture.samples > 1 => {
                desc.ViewDimension = D3D_SRV_DIMENSION_TEXTURE2DMS;
            }
            (Shape::Flat, Look::Whole(_)) => {
                desc.ViewDimension = D3D_SRV_DIMENSION_TEXTURE2D;
                desc.Anonymous.Texture2D = D3D11_TEX2D_SRV {
                    MostDetailedMip: first,
                    MipLevels: count,
                };
            }
            (Shape::Cube, Look::Whole(false)) => {
                desc.ViewDimension = D3D_SRV_DIMENSION_TEXTURECUBE;
                desc.Anonymous.TextureCube = D3D11_TEXCUBE_SRV {
                    MostDetailedMip: first,
                    MipLevels: count,
                };
            }
            _ => {
                desc.ViewDimension = D3D_SRV_DIMENSION_TEXTURE2DARRAY;
                desc.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_SRV {
                    MostDetailedMip: first,
                    MipLevels: count,
                    FirstArraySlice: 0,
                    ArraySize: layers,
                };
            }
        }
        let mut made = None;
        // SAFETY: as above.
        unsafe { device.CreateShaderResourceView(&self.resource, Some(&desc), Some(&mut made))? };
        let view = some(made)?;
        self.looks.borrow_mut().insert(key, view.clone());
        Ok(view)
    }
}

/// Memory of the processor the card copies to or from, for one layer.
pub struct Staging {
    pub texture: ID3D11Texture2D,
    pub size: (u32, u32),
    pub format: Format,
    bytes: usize,
}

impl Staging {
    pub fn new(device: &ID3D11Device, format: Format, (w, h): (u32, u32)) -> Result<Staging> {
        let bytes = u64::from(w) * u64::from(h) * format.bytes() as u64;
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || bytes > 1 << 31 {
            return Err(E_OUTOFMEMORY.into());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: names(format)[0],
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: (D3D11_CPU_ACCESS_READ.0 | D3D11_CPU_ACCESS_WRITE.0) as u32,
            MiscFlags: 0,
        };
        let mut made = None;
        // SAFETY: a complete description and a valid out-pointer.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut made))? };
        Ok(Staging {
            texture: some(made)?,
            size: (w, h),
            format,
            bytes: w as usize * format.bytes(),
        })
    }

    /// Run `each` with every row; `false`: the card is not done yet (only
    /// without `wait`).
    pub fn rows(
        &self,
        context: &ID3D11DeviceContext,
        how: D3D11_MAP,
        wait: bool,
        mut each: impl FnMut(usize, &mut [u8]),
    ) -> Result<bool> {
        use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
        let flags = if wait {
            0
        } else {
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `mapped` is valid; the rows lie `RowPitch` apart, each at
        // least `bytes` long, until `Unmap`; nobody else has them.
        unsafe {
            match context.Map(&self.texture, 0, how, flags, Some(&mut mapped)) {
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(false),
                other => other?,
            }
            for y in 0..self.size.1 as usize {
                let row = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                each(y, std::slice::from_raw_parts_mut(row, self.bytes));
            }
            context.Unmap(&self.texture, 0);
        }
        Ok(true)
    }
}
