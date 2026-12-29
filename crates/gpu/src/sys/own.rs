//! Our own shaders: stretched copies, clears of a part, the picture a page
//! shows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::core::{Error, Result};

use super::device::{Making, some};
use crate::command::Stage;

/// One of our pixel shaders.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Own {
    /// `[0]`: the value.
    Fill { scalar: u8 },
    /// As [`Own::Fill`], into the depths.
    FillDepth,
    /// `[0..4]`: scale and offset from target to source pixels; the bounds of
    /// the source; layer, way of [`crate::command::Keep`], linear; `volume`:
    /// the source is a 3D texture.
    Copy { scalar: u8, volume: bool },
    /// `samples`: the first of each pixel's.
    CopyDepth { samples: bool },
    /// The bit `w.y` of the stencils (0: any), where it is set.
    CopyStencil { samples: bool },
    /// The page's picture: turned over, with sound alpha. `[0]`: height, way.
    Show,
}

/// A triangle over the whole target.
const VERTEX: &str = "\
cbuffer C : register(b0) { float4 z; };
float4 main(uint i : SV_VertexID) : SV_Position {
return float4(i == 1u ? 3.0f : -1.0f, i == 2u ? 3.0f : -1.0f, z.x, 1.0f); }";

impl Own {
    fn code(self) -> String {
        let names = ["float4", "int4", "uint4"];
        match self {
            Own::Fill { scalar } => {
                let (ty, cast) = [
                    ("float4", "asfloat"),
                    ("int4", "asint"),
                    ("uint4", "asuint"),
                ][usize::from(scalar.min(2))];
                format!(
                    "cbuffer C : register(b1) {{ uint4 v; }};\n\
                     {ty} main(float4 p : SV_Position) : SV_Target {{ return {cast}(v); }}"
                )
            }
            Own::FillDepth => "void main(float4 p : SV_Position) {}".to_owned(),
            Own::Copy { scalar, volume } => {
                let ty = names[usize::from(scalar.min(2))];
                let (texture, at) = if volume {
                    ("Texture3D", "t.Load(int4(s, w.x, 0))")
                } else {
                    ("Texture2DArray", "t.Load(int4(s, w.x, 0))")
                };
                // (Beyond the source's edge a linear copy takes the edge.)
                let linear = if scalar == 0 {
                    "if (w.z) {\n\
                     float2 a = floor(q - 0.5f); float2 f = q - 0.5f - a;\n\
                     int2 lo = (int2)b.xy, hi = (int2)b.zw - 1;\n\
                     int2 i = clamp((int2)a, lo, hi), j = clamp((int2)a + 1, lo, hi);\n\
                     v = lerp(lerp(at(i), at(int2(j.x, i.y)), f.x), lerp(at(int2(i.x, j.y)), at(j), f.x), f.y);\n\
                     } else"
                } else {
                    ""
                };
                format!(
                    "cbuffer C : register(b1) {{ float4 m; float4 b; uint4 w; }};\n\
                     {texture}<{ty}> t : register(t0);\n\
                     {ty} at(int2 s) {{ return {at}; }}\n\
                     {ty} main(float4 p : SV_Position) : SV_Target {{\n\
                     float2 q = p.xy * m.xy + m.zw;\n\
                     if (any(q < b.xy) || any(q >= b.zw)) discard;\n\
                     {ty} v;\n{linear}\n v = at((int2)floor(q));\n\
                     if (w.y == 1u) v.w = 1;\n\
                     if (w.y == 2u) v = {ty}(v.xxx, 1);\n\
                     if (w.y == 3u) v = {ty}(0, 0, 0, v.w);\n\
                     if (w.y == 4u) v = v.xxxw;\n\
                     return v; }}"
                )
            }
            Own::CopyDepth { samples } => {
                let (texture, at) = if samples {
                    ("Texture2DMS", "t.Load((int2)floor(q), 0)")
                } else {
                    ("Texture2DArray", "t.Load(int4((int2)floor(q), w.x, 0))")
                };
                format!(
                    "cbuffer C : register(b1) {{ float4 m; float4 b; uint4 w; }};\n\
                     {texture}<float> t : register(t0);\n\
                     float main(float4 p : SV_Position) : SV_Depth {{\n\
                     float2 q = p.xy * m.xy + m.zw;\n\
                     if (any(q < b.xy) || any(q >= b.zw)) discard;\n\
                     return {at}; }}"
                )
            }
            Own::CopyStencil { samples } => {
                let (texture, at) = if samples {
                    ("Texture2DMS", "t.Load((int2)floor(q), 0)")
                } else {
                    ("Texture2DArray", "t.Load(int4((int2)floor(q), w.x, 0))")
                };
                format!(
                    "cbuffer C : register(b1) {{ float4 m; float4 b; uint4 w; }};\n\
                     {texture}<uint2> t : register(t0);\n\
                     void main(float4 p : SV_Position) {{\n\
                     float2 q = p.xy * m.xy + m.zw;\n\
                     if (any(q < b.xy) || any(q >= b.zw)) discard;\n\
                     if (w.y != 0u && ({at}.y & w.y) == 0u) discard; }}"
                )
            }
            Own::Show => "\
cbuffer C : register(b1) { uint4 w; };
Texture2DArray<float4> t : register(t0);
float4 main(float4 p : SV_Position) : SV_Target {
float4 v = saturate(t.Load(int4((int)p.x, (int)w.x - 1 - (int)p.y, 0, 0)));
if (w.y == 0u) v.w = 1.0f;
if (w.y == 1u) v.xyz = min(v.xyz, v.w);
if (w.y == 2u) v.xyz *= v.w;
return v; }"
                .to_owned(),
        }
    }
}

/// Our shaders and states, made when first needed.
pub struct Kit {
    vertex: RefCell<Option<ID3D11VertexShader>>,
    pixels: RefCell<HashMap<Own, ID3D11PixelShader>>,
    raster: ID3D11RasterizerState,
    blends: RefCell<HashMap<u8, ID3D11BlendState>>,
    depths: RefCell<HashMap<(bool, Option<u8>), ID3D11DepthStencilState>>,
    constants: [ID3D11Buffer; 2],
    modern: bool,
}

/// What a pass draws into and how.
#[derive(Clone, Copy)]
pub struct Pass<'a> {
    pub own: Own,
    pub color: Option<&'a ID3D11RenderTargetView>,
    pub depth: Option<&'a ID3D11DepthStencilView>,
    pub source: Option<&'a ID3D11ShaderResourceView>,
    /// Width and height of the target.
    pub size: (u32, u32),
    /// x0, y0, x1, y1.
    pub rect: [i32; 4],
    /// Components written.
    pub mask: u8,
    /// Depth of the triangle, if depths are written.
    pub z: Option<f32>,
    /// Stencil value and bits written.
    pub stencil: Option<(u8, u8)>,
    pub values: [u32; 12],
}

fn made(stage: Stage, code: &str, modern: bool) -> Result<Arc<[u8]>> {
    let made = Making::start(stage, code, "", modern).wait();
    made.map_err(|why| Error::new(E_FAIL, why))
}

impl Kit {
    pub fn new(device: &ID3D11Device, modern: bool) -> Result<Kit> {
        let desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            ScissorEnable: true.into(),
            DepthClipEnable: true.into(),
            ..Default::default()
        };
        let mut raster = None;
        // SAFETY: a complete description and a valid out-pointer.
        unsafe { device.CreateRasterizerState(&desc, Some(&mut raster))? };
        Ok(Kit {
            vertex: RefCell::default(),
            pixels: RefCell::default(),
            raster: some(raster)?,
            blends: RefCell::default(),
            depths: RefCell::default(),
            constants: [constants(device, 16)?, constants(device, 48)?],
            modern,
        })
    }

    fn vertex(&self, device: &ID3D11Device) -> Result<ID3D11VertexShader> {
        if let Some(shader) = &*self.vertex.borrow() {
            return Ok(shader.clone());
        }
        let code = made(Stage::Vertex, VERTEX, self.modern)?;
        let mut shader = None;
        // SAFETY: code of the compiler, and a valid out-pointer.
        unsafe { device.CreateVertexShader(&code, None, Some(&mut shader))? };
        *self.vertex.borrow_mut() = shader.clone();
        some(shader)
    }

    fn pixel(&self, device: &ID3D11Device, own: Own) -> Result<ID3D11PixelShader> {
        if let Some(shader) = self.pixels.borrow().get(&own) {
            return Ok(shader.clone());
        }
        let code = made(Stage::Pixel, &own.code(), self.modern)?;
        let mut shader = None;
        // SAFETY: as above.
        unsafe { device.CreatePixelShader(&code, None, Some(&mut shader))? };
        let shader = some(shader)?;
        self.pixels.borrow_mut().insert(own, shader.clone());
        Ok(shader)
    }

    fn blend(&self, device: &ID3D11Device, mask: u8) -> Result<ID3D11BlendState> {
        if let Some(state) = self.blends.borrow().get(&mask) {
            return Ok(state.clone());
        }
        let mut desc = D3D11_BLEND_DESC::default();
        desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: false.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_ZERO,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_ZERO,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: mask & 15,
        };
        let mut state = None;
        // SAFETY: a complete description and a valid out-pointer.
        unsafe { device.CreateBlendState(&desc, Some(&mut state))? };
        let state = some(state)?;
        self.blends.borrow_mut().insert(mask, state.clone());
        Ok(state)
    }

    fn depth(
        &self,
        device: &ID3D11Device,
        write: bool,
        stencil: Option<u8>,
    ) -> Result<ID3D11DepthStencilState> {
        let key = (write, stencil);
        if let Some(state) = self.depths.borrow().get(&key) {
            return Ok(state.clone());
        }
        let face = D3D11_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D11_STENCIL_OP_REPLACE,
            StencilDepthFailOp: D3D11_STENCIL_OP_REPLACE,
            StencilPassOp: D3D11_STENCIL_OP_REPLACE,
            StencilFunc: D3D11_COMPARISON_ALWAYS,
        };
        let desc = D3D11_DEPTH_STENCIL_DESC {
            DepthEnable: write.into(),
            DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ALL,
            DepthFunc: D3D11_COMPARISON_ALWAYS,
            StencilEnable: stencil.is_some().into(),
            StencilReadMask: 0xFF,
            StencilWriteMask: stencil.unwrap_or(0),
            FrontFace: face,
            BackFace: face,
        };
        let mut state = None;
        // SAFETY: as above.
        unsafe { device.CreateDepthStencilState(&desc, Some(&mut state))? };
        let state = some(state)?;
        self.depths.borrow_mut().insert(key, state.clone());
        Ok(state)
    }

    /// Draw a pass. All state of `context` is another one afterwards.
    pub fn run(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        pass: &Pass<'_>,
    ) -> Result<()> {
        let (w, h) = pass.size;
        let [x0, y0, x1, y1] = pass.rect;
        let rect = windows::Win32::Foundation::RECT {
            left: x0.clamp(0, w as i32),
            top: y0.clamp(0, h as i32),
            right: x1.clamp(0, w as i32),
            bottom: y1.clamp(0, h as i32),
        };
        if rect.left >= rect.right || rect.top >= rect.bottom {
            return Ok(());
        }
        let vertex = self.vertex(device)?;
        let pixel = self.pixel(device, pass.own)?;
        let blend = self.blend(device, pass.mask)?;
        let depth = self.depth(device, pass.z.is_some(), pass.stencil.map(|s| s.1))?;
        let viewport = D3D11_VIEWPORT {
            Width: w as f32,
            Height: h as f32,
            MaxDepth: 1.0,
            ..Default::default()
        };
        let z = [pass.z.unwrap_or(0.0).to_bits(), 0, 0, 0];
        // SAFETY: objects of this device; the values are as large as their
        // buffers; every slice lives until the call returns.
        unsafe {
            context.ClearState();
            for (buffer, values) in [
                (&self.constants[0], &z[..]),
                (&self.constants[1], &pass.values[..]),
            ] {
                context.UpdateSubresource(buffer, 0, None, values.as_ptr().cast(), 0, 0);
            }
            context.OMSetRenderTargets(Some(&[pass.color.cloned()]), pass.depth);
            context.OMSetBlendState(&blend, None, u32::MAX);
            context.OMSetDepthStencilState(&depth, pass.stencil.map_or(0, |s| u32::from(s.0)));
            context.RSSetState(&self.raster);
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetScissorRects(Some(&[rect]));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&vertex, None);
            context.PSSetShader(&pixel, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.constants[0].clone())]));
            context.PSSetConstantBuffers(1, Some(&[Some(self.constants[1].clone())]));
            context.PSSetShaderResources(0, Some(&[pass.source.cloned()]));
            context.Draw(3, 0);
            context.ClearState();
        }
        Ok(())
    }
}

/// A buffer of constants that changes as a whole.
fn constants(device: &ID3D11Device, bytes: u32) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        ..Default::default()
    };
    let mut buffer = None;
    // SAFETY: a complete description and a valid out-pointer.
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer))? };
    some(buffer)
}
