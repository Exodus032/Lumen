//! Native side of the JS WebGL 1/2 bindings: the numeric op table shared
//! with `webgl.js`, object management, uploads/readbacks and the draw path.

use std::sync::Arc;

use rquickjs::{Array, Ctx, Result, Value};

use lumen_gpu::command::Keep;

use super::card::{self, Gpu, Place};
use super::raster::{self, ColorTarget, DrawCall, TargetData, Targets, TfSpec};
use super::state::{
    ATTRIB_SLOTS, Attachment, AttribPointer, Berth, Buffer, ContextOptions, DRAW_BUFFERS,
    Framebuffer, GlContext, IndexedBinding, Program, Query, Renderbuffer, SamplerObject,
    SamplerSpec, TEXTURE_UNITS, Texture, TransformFeedback, UNIFORM_BINDINGS, dim_of_target, g,
    gl_type_of,
};
use super::tex::{self, Image, Texels, e};
use super::vm::{Base, Dim, Sampler, Stage};
use super::{Realm, Store, bc};
use crate::natives::{js_bytes, js_bytes_up_to};

/// Op codes for the generic `call` native. Mirrored in `webgl.js`.
pub mod op {
    pub const CREATE: u32 = 1;
    pub const CREATE_SHADER: u32 = 2;
    pub const DELETE: u32 = 3;
    pub const IS_OBJECT: u32 = 4;
    pub const BIND_BUFFER: u32 = 5;
    pub const BIND_TEXTURE: u32 = 6;
    pub const ACTIVE_TEXTURE: u32 = 7;
    pub const TEX_PARAMETER: u32 = 8;
    pub const GENERATE_MIPMAP: u32 = 9;
    pub const SHADER_SOURCE: u32 = 10;
    pub const COMPILE_SHADER: u32 = 11;
    pub const GET_SHADER_PARAMETER: u32 = 12;
    pub const GET_SHADER_INFO_LOG: u32 = 13;
    pub const GET_SHADER_SOURCE: u32 = 14;
    pub const ATTACH_SHADER: u32 = 15;
    pub const DETACH_SHADER: u32 = 16;
    pub const BIND_ATTRIB_LOCATION: u32 = 17;
    pub const LINK_PROGRAM: u32 = 18;
    pub const GET_PROGRAM_PARAMETER: u32 = 19;
    pub const GET_PROGRAM_INFO_LOG: u32 = 20;
    pub const GET_ATTACHED_SHADERS: u32 = 21;
    pub const GET_ACTIVE_ATTRIB: u32 = 22;
    pub const GET_ACTIVE_UNIFORM: u32 = 23;
    pub const USE_PROGRAM: u32 = 24;
    pub const GET_ATTRIB_LOCATION: u32 = 25;
    pub const GET_UNIFORM_LOCATION: u32 = 26;
    pub const BIND_FRAMEBUFFER: u32 = 27;
    pub const FRAMEBUFFER_TEXTURE: u32 = 28;
    pub const FRAMEBUFFER_RENDERBUFFER: u32 = 29;
    pub const CHECK_FRAMEBUFFER_STATUS: u32 = 30;
    pub const BIND_RENDERBUFFER: u32 = 31;
    pub const RENDERBUFFER_STORAGE: u32 = 32;
    pub const ENABLE: u32 = 33;
    pub const DISABLE: u32 = 34;
    pub const IS_ENABLED: u32 = 35;
    pub const BLEND_COLOR: u32 = 36;
    pub const BLEND_EQUATION: u32 = 37;
    pub const BLEND_FUNC: u32 = 38;
    pub const CLEAR: u32 = 39;
    pub const CLEAR_COLOR: u32 = 40;
    pub const CLEAR_DEPTH: u32 = 41;
    pub const CLEAR_STENCIL: u32 = 42;
    pub const COLOR_MASK: u32 = 43;
    pub const CULL_FACE: u32 = 44;
    pub const DEPTH_FUNC: u32 = 45;
    pub const DEPTH_MASK: u32 = 46;
    pub const DEPTH_RANGE: u32 = 47;
    pub const FRONT_FACE: u32 = 48;
    pub const LINE_WIDTH: u32 = 49;
    pub const PIXEL_STOREI: u32 = 50;
    pub const POLYGON_OFFSET: u32 = 51;
    pub const SCISSOR: u32 = 52;
    pub const VIEWPORT: u32 = 53;
    pub const STENCIL_FUNC: u32 = 54;
    pub const STENCIL_MASK: u32 = 55;
    pub const STENCIL_OP: u32 = 56;
    pub const GET_ERROR: u32 = 57;
    pub const SET_ERROR: u32 = 58;
    pub const VERTEX_ATTRIB_POINTER: u32 = 59;
    pub const ENABLE_VERTEX_ATTRIB_ARRAY: u32 = 60;
    pub const VERTEX_ATTRIB: u32 = 61;
    pub const DRAW: u32 = 62;
    pub const GET_PARAMETER: u32 = 63;
    pub const GET_EXTENSION: u32 = 64;
    pub const GET_SUPPORTED_EXTENSIONS: u32 = 65;
    pub const GET_SHADER_PRECISION_FORMAT: u32 = 66;
    pub const GET_TEX_PARAMETER: u32 = 67;
    pub const GET_RENDERBUFFER_PARAMETER: u32 = 68;
    pub const VALIDATE_PROGRAM: u32 = 69;
    pub const GET_UNIFORM: u32 = 70;
    pub const GET_VERTEX_ATTRIB: u32 = 71;
    pub const BIND_VERTEX_ARRAY: u32 = 72;
    pub const VERTEX_ATTRIB_DIVISOR: u32 = 73;
    pub const DRAW_BUFFERS: u32 = 74;
    pub const BIND_BUFFER_RANGE: u32 = 75;
    pub const GET_UNIFORM_BLOCK_INDEX: u32 = 76;
    pub const UNIFORM_BLOCK_BINDING: u32 = 77;
    pub const GET_ACTIVE_UNIFORM_BLOCK_PARAMETER: u32 = 78;
    pub const GET_ACTIVE_UNIFORM_BLOCK_NAME: u32 = 79;
    pub const GET_UNIFORM_INDICES: u32 = 80;
    pub const GET_ACTIVE_UNIFORMS: u32 = 81;
    pub const TEX_STORAGE: u32 = 82;
    pub const BIND_SAMPLER: u32 = 83;
    pub const SAMPLER_PARAMETER: u32 = 84;
    pub const GET_SAMPLER_PARAMETER: u32 = 85;
    pub const BEGIN_QUERY: u32 = 86;
    pub const END_QUERY: u32 = 87;
    pub const GET_QUERY_RESULT: u32 = 88;
    pub const GET_QUERY: u32 = 89;
    pub const COPY_BUFFER_SUB_DATA: u32 = 90;
    pub const BLIT_FRAMEBUFFER: u32 = 91;
    pub const CLEAR_BUFFER: u32 = 92;
    pub const READ_BUFFER: u32 = 93;
    pub const GET_FRAG_DATA_LOCATION: u32 = 94;
    pub const GET_INDEXED_PARAMETER: u32 = 95;
    pub const GET_INTERNALFORMAT_PARAMETER: u32 = 96;
    pub const GET_FRAMEBUFFER_ATTACHMENT_PARAMETER: u32 = 97;
    pub const GET_BUFFER_PARAMETER: u32 = 98;
    pub const COPY_TEX_IMAGE: u32 = 99;
    pub const BIND_TRANSFORM_FEEDBACK: u32 = 100;
    pub const BEGIN_TRANSFORM_FEEDBACK: u32 = 101;
    pub const END_TRANSFORM_FEEDBACK: u32 = 102;
    pub const PAUSE_TRANSFORM_FEEDBACK: u32 = 103;
    pub const TRANSFORM_FEEDBACK_VARYINGS: u32 = 104;
    pub const GET_TRANSFORM_FEEDBACK_VARYING: u32 = 105;
    pub const HINT: u32 = 106;
    pub const SAMPLE_COVERAGE: u32 = 107;
    pub const DRAWING_BUFFER_STORAGE: u32 = 108;
}

/// Object kinds of `CREATE`/`DELETE`/`IS_OBJECT`.
mod kind {
    pub const BUFFER: u32 = 0;
    pub const TEXTURE: u32 = 1;
    pub const SHADER: u32 = 2;
    pub const PROGRAM: u32 = 3;
    pub const FRAMEBUFFER: u32 = 4;
    pub const RENDERBUFFER: u32 = 5;
    pub const VERTEX_ARRAY: u32 = 6;
    pub const SAMPLER: u32 = 7;
    pub const QUERY: u32 = 8;
    pub const TRANSFORM_FEEDBACK: u32 = 9;
}

const INVALID_INDEX: f64 = 4_294_967_295.0;

/// `MAX_TEXTURE_SIZE`, `MAX_CUBE_MAP_TEXTURE_SIZE` and
/// `MAX_RENDERBUFFER_SIZE` ([`tex::MAX_TEXELS`] and the budget of the tab
/// limit the memory).
pub(super) const MAX_TEXTURE_SIZE: u32 = 8192;
/// `MAX_3D_TEXTURE_SIZE` and `MAX_ARRAY_TEXTURE_LAYERS`.
const MAX_LAYERS: u32 = 2048;
const MAX_SAMPLES: u32 = raster::MAX_SAMPLES as u32;

/// Extensions with a working implementation (Chrome's names and order).
const EXTENSIONS_2: &[&str] = &[
    "EXT_color_buffer_float",
    "EXT_color_buffer_half_float",
    "EXT_float_blend",
    "EXT_texture_compression_bptc",
    "EXT_texture_compression_rgtc",
    "EXT_texture_filter_anisotropic",
    "KHR_parallel_shader_compile",
    "OES_texture_float_linear",
    "WEBGL_compressed_texture_s3tc",
    "WEBGL_compressed_texture_s3tc_srgb",
    "WEBGL_debug_renderer_info",
    "WEBGL_debug_shaders",
    "WEBGL_lose_context",
    "WEBGL_multi_draw",
];
const EXTENSIONS_1: &[&str] = &[
    "ANGLE_instanced_arrays",
    "EXT_blend_minmax",
    "EXT_color_buffer_half_float",
    "EXT_float_blend",
    "EXT_frag_depth",
    "EXT_shader_texture_lod",
    "EXT_texture_compression_bptc",
    "EXT_texture_compression_rgtc",
    "EXT_texture_filter_anisotropic",
    "EXT_sRGB",
    "KHR_parallel_shader_compile",
    "OES_element_index_uint",
    "OES_standard_derivatives",
    "OES_texture_float",
    "OES_texture_float_linear",
    "OES_texture_half_float",
    "OES_texture_half_float_linear",
    "OES_vertex_array_object",
    "WEBGL_color_buffer_float",
    "WEBGL_compressed_texture_s3tc",
    "WEBGL_compressed_texture_s3tc_srgb",
    "WEBGL_debug_renderer_info",
    "WEBGL_debug_shaders",
    "WEBGL_depth_texture",
    "WEBGL_lose_context",
    "WEBGL_multi_draw",
];

fn null<'js>(ctx: &Ctx<'js>) -> Value<'js> {
    Value::new_null(ctx.clone())
}

fn undef<'js>(ctx: &Ctx<'js>) -> Value<'js> {
    Value::new_undefined(ctx.clone())
}

fn num<'js>(ctx: &Ctx<'js>, v: f64) -> Value<'js> {
    Value::new_number(ctx.clone(), v)
}

fn boolean<'js>(ctx: &Ctx<'js>, v: bool) -> Value<'js> {
    Value::new_bool(ctx.clone(), v)
}

fn string<'js>(ctx: &Ctx<'js>, v: &str) -> Value<'js> {
    rquickjs::String::from_str(ctx.clone(), v)
        .map(|s| s.into_value())
        .unwrap_or_else(|_| null(ctx))
}

fn array<'js>(ctx: &Ctx<'js>, values: &[f64]) -> Result<Value<'js>> {
    let a = Array::new(ctx.clone())?;
    for (i, v) in values.iter().enumerate() {
        a.set(i, *v)?;
    }
    Ok(a.into_value())
}

/// `surface` if script may name it, else 0 (none).
fn usable(sh: &Realm, surface: u32) -> u32 {
    let known = sh.handles.borrow().contains(surface);
    if known { surface } else { 0 }
}

/// Create a context for a canvas with the given surface.
/// `flags`: alpha 1, depth 2, stencil 4, antialias 8, premultipliedAlpha
/// 16, preserveDrawingBuffer 32, WebGL 2 64.
pub fn create(sh: &Realm, surface: u32, width: u32, height: u32, flags: u32) -> u32 {
    let opts = ContextOptions {
        alpha: flags & 1 != 0,
        depth: flags & 2 != 0,
        stencil: flags & 4 != 0,
        antialias: flags & 8 != 0,
        premultiplied_alpha: flags & 16 != 0,
        preserve: flags & 32 != 0,
        webgl2: flags & 64 != 0,
    };
    let mut store = sh.gl.borrow_mut();
    let tab = store.tab.get_or_insert_with(|| sh.host.tab());
    sh.pace.borrow_mut().join(tab, sh.host.pace_notice());
    let (share, evicted) = tab.join(sh.host.eviction_notice());
    if evicted {
        sh.host
            .warn("WARNING: Too many active WebGL contexts. Oldest context will be lost.");
    }
    let surface = usable(sh, surface);
    let wanted = lumen_gpu::allowed() && tab.may_use_card();
    let berth = wanted.then(|| {
        let (tab, lost) = (tab.clone(), sh.host.eviction_notice());
        Box::new(move || {
            let still = lumen_gpu::allowed() && tab.may_use_card();
            still.then(|| Gpu::open(false, lost)).flatten()
        }) as Berth
    });
    let canvas = sh.canvas.clone();
    let mut context = GlContext::new(share, canvas, surface, width, height, &opts, berth);
    if wanted {
        context.arrival = Some(sh.host.arrival_notice());
    }
    store.insert(context)
}

/// See [`GlContext::board`].
fn board(sh: &Realm, ctx: &mut GlContext) {
    if ctx.board() {
        sh.pace.borrow_mut().on_card();
    }
}

/// Calls that make, change or draw texels, or keep something on the card.
fn needs_card(opcode: u32) -> bool {
    matches!(
        opcode,
        op::DRAW
            | op::CLEAR
            | op::CLEAR_BUFFER
            | op::BLIT_FRAMEBUFFER
            | op::LINK_PROGRAM
            | op::GENERATE_MIPMAP
            | op::RENDERBUFFER_STORAGE
            | op::DRAWING_BUFFER_STORAGE
            | op::TEX_STORAGE
            | op::COPY_TEX_IMAGE
            | op::BEGIN_QUERY
            | op::BEGIN_TRANSFORM_FEEDBACK
    )
}

pub fn resize(sh: &Realm, handle: u32, surface: u32, width: u32, height: u32) {
    if let Some(mut c) = context(sh, handle) {
        c.surface = usable(sh, surface);
        c.resize(width, height);
    }
}

pub fn upload(sh: &Realm, handle: u32) {
    let shown = context(sh, handle).is_some_and(|mut c| c.upload());
    if shown {
        sh.host.painted();
    }
}

pub fn frame(sh: &Realm, handle: u32, surface: u32) -> bool {
    let Some(mut c) = context(sh, handle) else {
        return false;
    };
    c.surface = usable(sh, surface);
    let (drawn, current) = (c.dirty, c.frame());
    drop(c);
    if drawn {
        sh.host.painted();
    }
    current
}

pub fn take(sh: &Realm, handle: u32, surface: u32) {
    if let Some(mut c) = context(sh, handle) {
        c.take_frame(usable(sh, surface));
    }
}

pub fn release(sh: &Realm, handle: u32) {
    sh.gl.borrow_mut().contexts.remove(&handle);
}

fn context<'a>(sh: &'a Realm, handle: u32) -> Option<std::cell::RefMut<'a, GlContext>> {
    std::cell::RefMut::filter_map(sh.gl.borrow_mut(), |store: &mut Store| {
        store.contexts.get_mut(&handle)
    })
    .ok()
}

/// Buffer bound to `target`, with INVALID_ENUM/INVALID_OPERATION set.
fn target_buffer(ctx: &mut GlContext, target: u32) -> Option<u32> {
    match ctx.bound_buffer(target) {
        None => {
            ctx.set_error(g::INVALID_ENUM);
            None
        }
        Some(0) => {
            ctx.set_error(g::INVALID_OPERATION);
            None
        }
        Some(id) => Some(id),
    }
}

/// `bufferData(target, data | size, usage)`.
pub fn buffer_data(
    sh: &Realm,
    handle: u32,
    target: u32,
    data: Option<Value<'_>>,
    usage: u32,
    size: f64,
) -> bool {
    let Some(mut ctx) = context(sh, handle) else {
        return false;
    };
    let Some(id) = target_buffer(&mut ctx, target) else {
        return false;
    };
    let mut room = ctx.room();
    let bytes = match data {
        Some(v) => match js_bytes(v) {
            Some(b) if room.claim(b.len() as u64) => b,
            Some(_) => {
                ctx.set_error(g::OUT_OF_MEMORY);
                return false;
            }
            None => {
                ctx.set_error(g::INVALID_VALUE);
                return false;
            }
        },
        None => {
            if !(0.0..=2_147_483_647.0).contains(&size) {
                ctx.set_error(g::INVALID_VALUE);
                return false;
            }
            if !room.claim(size as u64) {
                ctx.set_error(g::OUT_OF_MEMORY);
                return false;
            }
            vec![0; size as usize]
        }
    };
    if let Some(buffer) = ctx.buffers.get_mut(&id) {
        buffer.data = bytes;
        buffer.usage = usage;
        buffer.touch(0..buffer.data.len());
        true
    } else {
        false
    }
}

pub fn buffer_sub_data(sh: &Realm, handle: u32, target: u32, offset: f64, data: Value<'_>) -> bool {
    let Some(mut ctx) = context(sh, handle) else {
        return false;
    };
    let Some(id) = target_buffer(&mut ctx, target) else {
        return false;
    };
    let Some(bytes) = js_bytes(data) else {
        ctx.set_error(g::INVALID_VALUE);
        return false;
    };
    let ok = ctx.buffers.get_mut(&id).is_some_and(|buffer| {
        let at = offset.max(0.0) as usize;
        if offset < 0.0 || at + bytes.len() > buffer.data.len() {
            return false;
        }
        buffer.data[at..at + bytes.len()].copy_from_slice(&bytes);
        buffer.touch(at..at + bytes.len());
        true
    });
    if !ok {
        ctx.set_error(g::INVALID_VALUE);
    }
    ok
}

/// `getBufferSubData`: the bytes to copy into the destination view.
pub fn get_buffer_sub_data(
    sh: &Realm,
    handle: u32,
    target: u32,
    offset: f64,
    length: f64,
) -> Option<Vec<u8>> {
    let mut ctx = context(sh, handle)?;
    let id = target_buffer(&mut ctx, target)?;
    let data = &ctx.buffers.get(&id)?.data;
    let (at, n) = (offset.max(0.0) as usize, length.max(0.0) as usize);
    match data.get(at..at.checked_add(n)?) {
        Some(bytes) if offset >= 0.0 => Some(bytes.to_vec()),
        _ => {
            ctx.set_error(g::INVALID_VALUE);
            None
        }
    }
}

/// Upload texel data: `nums` = [sub, target, level, internalformat, x, y,
/// z, width, height, depth, border, format, type]. `pixels` is a
/// `Uint8Array` view, a PIXEL_UNPACK_BUFFER offset (number) or null.
/// `flags`: 1 = the source is premultiplied (DOM image), 2 = the source is
/// RGBA bytes of a DOM image/canvas/ImageData, 4 = they stay as they are
/// (`ImageBitmap`).
pub fn tex_data(
    sh: &Realm,
    handle: u32,
    nums: &[f64],
    pixels: Option<Value<'_>>,
    flags: u32,
) -> bool {
    let Some(mut ctx) = context(sh, handle) else {
        return false;
    };
    board(sh, &mut ctx);
    let n = |i: usize| nums.get(i).copied().unwrap_or(0.0);
    let u = |i: usize| n(i).max(0.0) as u32;
    let sub = n(0) != 0.0;
    let target = u(1);
    let level = u(2);
    let (x, y, z) = (u(4), u(5), u(6));
    let (w, h, d) = (u(7), u(8), u(9).max(1));
    let (format, ty) = (u(11), u(12));
    let dom = flags & 2 != 0;
    let is_3d = matches!(target, g::TEXTURE_3D | g::TEXTURE_2D_ARRAY);
    let face =
        if (g::TEXTURE_CUBE_MAP_POSITIVE_X..=g::TEXTURE_CUBE_MAP_NEGATIVE_Z).contains(&target) {
            Some(target - g::TEXTURE_CUBE_MAP_POSITIVE_X)
        } else {
            None
        };
    if !(target == g::TEXTURE_2D || face.is_some() || (is_3d && ctx.webgl2)) {
        ctx.set_error(g::INVALID_ENUM);
        return false;
    }
    if nums.iter().skip(1).take(9).any(|v| *v < 0.0) || !fits_level(target, level, [w, h, d]) {
        ctx.set_error(g::INVALID_VALUE);
        return false;
    }
    if !sub && bc::block_bytes(u(3)).is_some() {
        ctx.set_error(g::INVALID_OPERATION);
        return false;
    }
    let id = ctx.bound_texture(target);
    if id == 0 || !ctx.textures.contains_key(&id) {
        ctx.set_error(g::INVALID_OPERATION);
        return false;
    }
    // Source bytes: no more than are read. (Programs compiled to WebAssembly
    // hand over their whole memory from some place on.)
    let most = match tex::pixel_bytes(format, ty) {
        _ if dom => usize::MAX,
        Some(bpp) => ctx.state.unpack.required(w, h, d, bpp),
        None => 0,
    };
    let bytes: Option<Vec<u8>> = match &pixels {
        Some(v) if v.is_number() => {
            let off = v.as_number().unwrap_or(0.0).max(0.0) as usize;
            let pbo = ctx.state.pixel_unpack_buffer;
            match ctx.buffers.get(&pbo) {
                Some(b) if pbo != 0 => {
                    let rest = b.data.get(off..).unwrap_or(&[]);
                    Some(rest[..rest.len().min(most)].to_vec())
                }
                _ => {
                    ctx.set_error(g::INVALID_OPERATION);
                    return false;
                }
            }
        }
        Some(v) => js_bytes_up_to(v.clone(), most),
        None => None,
    };
    if bytes.is_some()
        && !dom
        && pixels.as_ref().is_some_and(|v| !v.is_number())
        && ctx.state.pixel_unpack_buffer != 0
    {
        ctx.set_error(g::INVALID_OPERATION);
        return false;
    }
    let (src_format, src_type) = if dom {
        (e::RGBA, e::UNSIGNED_BYTE)
    } else {
        (format, ty)
    };
    let store = if dom {
        tex::Store {
            alignment: 1,
            ..tex::Store::default()
        }
    } else {
        ctx.state.unpack
    };
    let as_is = flags & 4 != 0;
    let flips = ctx.state.unpack_flip_y && !as_is;
    let (sw, sh) = (u(13), u(14));
    let (bytes, flips) = match bytes {
        Some(all) if dom && (w, h, d) != (sw, sh, 1) => {
            let Some(part) = part_of_picture(&all, [sw, sh], [w, h, d], flips, &ctx.state.unpack)
            else {
                ctx.set_error(g::INVALID_OPERATION);
                return false;
            };
            (Some(part), false)
        }
        other => (other, flips),
    };
    let want_premul = ctx.state.unpack_premultiply;
    let src_premul = flags & 1 != 0;
    let upload_flags = tex::UploadFlags {
        flip_y: flips && (dom || !is_3d),
        premultiply: want_premul && !src_premul && format_has_alpha(src_format) && !as_is,
        unpremultiply: src_premul && !want_premul,
    };
    let mut room = ctx.room();
    let place = Place::of(&ctx, dim_of_face(target));
    let Some(texture) = ctx.textures.get_mut(&id) else {
        return false;
    };
    if texture.target == 0 {
        texture.target = if face.is_some() {
            g::TEXTURE_CUBE_MAP
        } else {
            target
        };
    }
    let layer = face.unwrap_or(0);
    let result = if sub {
        let Some(slot) = texture
            .levels
            .get_mut(level as usize)
            .and_then(|l| l.as_mut())
        else {
            ctx.set_error(g::INVALID_OPERATION);
            return false;
        };
        if bc::block_bytes(slot.format.internal).is_some() {
            ctx.set_error(g::INVALID_OPERATION);
            return false;
        }
        let img = Arc::make_mut(slot);
        let zz = if is_3d { z } else { layer };
        if !(inside(x, w, img.w) && inside(y, h, img.h) && inside(zz, d, img.d)) {
            ctx.set_error(g::INVALID_VALUE);
            return false;
        }
        if dom && img.format.is_integer() {
            ctx.set_error(g::INVALID_OPERATION);
            return false;
        }
        match &bytes {
            Some(b) => card::write(img, [x, y, zz, w, h, d], |img, part| {
                tex::unpack_into(img, part, b, src_format, src_type, &store, upload_flags)
            }),
            None => {
                ctx.set_error(g::INVALID_VALUE);
                return false;
            }
        }
    } else {
        if texture.immutable_levels.is_some() {
            ctx.set_error(g::INVALID_OPERATION);
            return false;
        }
        let internal = u(3);
        let internal =
            if tex::info(internal).is_some_and(|f| f.internal != format || is_sized(internal)) {
                internal
            } else {
                match tex::unsized_internal(format, ty) {
                    Some(i) => i,
                    None => {
                        ctx.set_error(g::INVALID_OPERATION);
                        return false;
                    }
                }
            };
        let Some(fmt) = tex::info(internal) else {
            ctx.set_error(g::INVALID_VALUE);
            return false;
        };
        if fmt.kind == tex::Kind::Stencil {
            ctx.set_error(g::INVALID_ENUM);
            return false;
        }
        if face.is_some() && w != h {
            ctx.set_error(g::INVALID_VALUE);
            return false;
        }
        let depth = if face.is_some() { 6 } else { d };
        // Cube faces share one 6-layer image per level.
        let mut img = match (face, texture.level(level)) {
            (Some(_), Some(existing))
                if existing.w == w
                    && existing.h == h
                    && existing.format == fmt
                    && existing.d == 6 =>
            {
                (**existing).clone()
            }
            _ => match place.image(&mut room, fmt, [w, h, depth]) {
                Some(img) => img,
                None => {
                    ctx.set_error(g::OUT_OF_MEMORY);
                    return false;
                }
            },
        };
        let ok = match &bytes {
            Some(b) => card::write(&mut img, [0, 0, layer, w, h, d], |img, part| {
                tex::unpack_into(img, part, b, src_format, src_type, &store, upload_flags)
            }),
            None => true,
        };
        if ok {
            texture.set_level(level, img);
        }
        ok
    };
    if !result {
        ctx.set_error(g::INVALID_OPERATION);
    }
    result
}

/// The part `size` of an RGBA picture `whole` that the `UNPACK_*` parameters
/// choose; `flips`: of the picture upside down.
fn part_of_picture(
    all: &[u8],
    [sw, sh]: [u32; 2],
    [w, h, d]: [u32; 3],
    flips: bool,
    store: &tex::Store,
) -> Option<Vec<u8>> {
    let slice = match store.image_height {
        0 => h as usize,
        n => n as usize,
    };
    let (x, w) = (store.skip_pixels as usize, w as usize);
    let (sw, sh) = (sw as usize, sh as usize);
    let first = store.skip_rows as usize + store.skip_images as usize * slice;
    if x + w > sw {
        return None;
    }
    let mut out = Vec::with_capacity(w * h as usize * 4);
    for z in 0..d as usize {
        for y in 0..h as usize {
            let row = first + z * slice + y;
            let row = if flips { sh.checked_sub(row + 1)? } else { row };
            let at = (row * sw + x) * 4;
            out.extend_from_slice(all.get(at..at + w * 4)?);
        }
    }
    Some(out)
}

/// The kind of texture a `texImage*` target belongs to.
fn dim_of_face(target: u32) -> Option<Dim> {
    let faces = g::TEXTURE_CUBE_MAP_POSITIVE_X..=g::TEXTURE_CUBE_MAP_NEGATIVE_Z;
    if faces.contains(&target) {
        return Some(Dim::Cube);
    }
    dim_of_target(target)
}

fn inside(at: u32, n: u32, size: u32) -> bool {
    u64::from(at) + u64::from(n) <= u64::from(size)
}

/// Whether mip `level` of a texture can be this large.
fn fits_level(target: u32, level: u32, [w, h, d]: [u32; 3]) -> bool {
    let (side, layers) = match target {
        g::TEXTURE_3D => (MAX_LAYERS, MAX_LAYERS.checked_shr(level).unwrap_or(0)),
        g::TEXTURE_2D_ARRAY => (MAX_TEXTURE_SIZE, MAX_LAYERS),
        _ => (MAX_TEXTURE_SIZE, 1),
    };
    let side = side.checked_shr(level).unwrap_or(0);
    side > 0 && w <= side && h <= side && d <= layers.max(1)
}

/// The compressed format `internal` if the page enabled it.
fn compressed_format(ctx: &GlContext, internal: u32) -> Option<tex::Format> {
    let (extension, _) = bc::EXTENSIONS
        .iter()
        .find(|(_, formats)| formats.contains(&internal))?;
    if !ctx.extensions.contains(*extension) {
        return None;
    }
    bc::info(internal)
}

/// `compressedTexImage*` and `compressedTexSubImage*`: `nums` = [sub,
/// target, level, format, x, y, z, width, height, depth, border, size].
/// `data` is a `Uint8Array` or a PIXEL_UNPACK_BUFFER offset, from which
/// `size` bytes are read.
pub fn compressed_tex_data(sh: &Realm, handle: u32, nums: &[f64], data: Value<'_>) {
    let Some(mut ctx) = context(sh, handle) else {
        return;
    };
    board(sh, &mut ctx);
    if let Err(error) = upload_compressed(&mut ctx, nums, data) {
        ctx.set_error(error);
    }
}

fn upload_compressed(
    ctx: &mut GlContext,
    nums: &[f64],
    data: Value<'_>,
) -> std::result::Result<(), u32> {
    let n = |i: usize| nums.get(i).copied().unwrap_or(0.0);
    let u = |i: usize| n(i).max(0.0) as u32;
    let (sub, target, level) = (n(0) != 0.0, u(1), u(2));
    let (x, y, z) = (u(4), u(5), u(6));
    let (w, h, d) = (u(7), u(8), u(9));
    let face = (g::TEXTURE_CUBE_MAP_POSITIVE_X..=g::TEXTURE_CUBE_MAP_NEGATIVE_Z)
        .contains(&target)
        .then(|| target - g::TEXTURE_CUBE_MAP_POSITIVE_X);
    let is_3d = matches!(target, g::TEXTURE_3D | g::TEXTURE_2D_ARRAY);
    if !(target == g::TEXTURE_2D || face.is_some() || is_3d && ctx.webgl2) {
        return Err(g::INVALID_ENUM);
    }
    let format = compressed_format(ctx, u(3)).ok_or(g::INVALID_ENUM)?;
    let negative = nums.iter().any(|v| *v < 0.0);
    if negative || n(10) != 0.0 || !fits_level(target, level, [w, h, d]) {
        return Err(g::INVALID_VALUE);
    }
    if face.is_some() && !sub && w != h {
        return Err(g::INVALID_VALUE);
    }
    // Only BPTC has 3D textures.
    if target == g::TEXTURE_3D && !bc::EXTENSIONS[2].1.contains(&format.internal) {
        return Err(g::INVALID_OPERATION);
    }
    let bytes = if let Some(offset) = data.as_number() {
        let pbo = ctx.state.pixel_unpack_buffer;
        let buffer = ctx.buffers.get(&pbo).filter(|_| pbo != 0);
        let buffer = buffer.ok_or(g::INVALID_OPERATION)?;
        if bc::size(format.internal, w, h, d) != Some(u(11) as usize) {
            return Err(g::INVALID_VALUE);
        }
        let from = buffer.data.get(offset.max(0.0) as usize..);
        let bytes = from.and_then(|b| b.get(..u(11) as usize));
        bytes.ok_or(g::INVALID_OPERATION)?.to_vec()
    } else {
        if ctx.state.pixel_unpack_buffer != 0 {
            return Err(g::INVALID_OPERATION);
        }
        js_bytes(data).ok_or(g::INVALID_VALUE)?
    };
    let id = ctx.bound_texture(target);
    let mut room = ctx.room();
    let place = Place::of(ctx, dim_of_face(target));
    let texture = ctx.textures.get_mut(&id).ok_or(g::INVALID_OPERATION)?;
    let whole = |side: u32| side.is_multiple_of(bc::SIDE);
    if sub {
        let slot = texture.levels.get_mut(level as usize);
        let slot = slot.and_then(|l| l.as_mut());
        let slot = slot
            .filter(|i| i.format == format)
            .ok_or(g::INVALID_OPERATION)?;
        let layer = if is_3d { z } else { face.unwrap_or(0) };
        if !(inside(x, w, slot.w) && inside(y, h, slot.h) && inside(layer, d, slot.d)) {
            return Err(g::INVALID_VALUE);
        }
        // Whole blocks, except at the far edges.
        let blocks =
            whole(x) && whole(y) && (whole(w) || x + w == slot.w) && (whole(h) || y + h == slot.h);
        if !blocks {
            return Err(g::INVALID_OPERATION);
        }
        if bc::size(format.internal, w, h, d) != Some(bytes.len()) {
            return Err(g::INVALID_VALUE);
        }
        card::write(
            Arc::make_mut(slot),
            [x, y, layer, w, h, d],
            |image, part| {
                bc::decode(image, part, &bytes);
                true
            },
        );
        return Ok(());
    }
    if texture.immutable_levels.is_some() {
        return Err(g::INVALID_OPERATION);
    }
    // (The first level has whole blocks; what it was follows from this one.)
    if !whole(w << level) || !whole(h << level) {
        return Err(g::INVALID_OPERATION);
    }
    if bc::size(format.internal, w, h, d) != Some(bytes.len()) {
        return Err(g::INVALID_VALUE);
    }
    let layers = if face.is_some() { 6 } else { d };
    let same = |i: &&Arc<Image>| (i.w, i.h, i.d, i.format) == (w, h, layers, format);
    let mut image = match texture.level(level).filter(same) {
        // (The other faces stay.)
        Some(existing) if face.is_some() => (**existing).clone(),
        _ => place
            .image(&mut room, format, [w, h, layers])
            .ok_or(g::OUT_OF_MEMORY)?,
    };
    let part = [0, 0, face.unwrap_or(0), w, h, d];
    card::write(&mut image, part, |image, part| {
        bc::decode(image, part, &bytes);
        true
    });
    texture.set_level(level, image);
    Ok(())
}

fn is_sized(internal: u32) -> bool {
    !matches!(
        internal,
        e::RGBA
            | e::RGB
            | e::LUMINANCE
            | e::ALPHA
            | e::LUMINANCE_ALPHA
            | e::DEPTH_COMPONENT
            | e::DEPTH_STENCIL
            | e::SRGB_EXT
            | e::SRGB_ALPHA_EXT
    )
}

fn format_has_alpha(format: u32) -> bool {
    matches!(
        format,
        e::RGBA | e::LUMINANCE_ALPHA | e::ALPHA | e::SRGB_ALPHA_EXT
    )
}

/// Colour image and layer `readPixels`/`copyTex*`/`blit` read from (the
/// read framebuffer's read buffer), with the canvas→internal scale.
struct ReadSource {
    image: Arc<Image>,
    layer: u32,
    /// Internal pixels per framebuffer pixel (default framebuffer only).
    scale: (f32, f32),
    opaque: bool,
}

fn read_source(ctx: &mut GlContext) -> Option<ReadSource> {
    let fb_id = ctx.state.read_framebuffer;
    if fb_id == 0 {
        ctx.settle_frame();
        ctx.resolve();
        if ctx.state.default_read_buffer == g::NONE {
            ctx.set_error(g::INVALID_OPERATION);
            return None;
        }
        return Some(ReadSource {
            image: ctx.color.clone(),
            layer: 0,
            scale: (ctx.sx, ctx.sy),
            opaque: !ctx.alpha,
        });
    }
    if ctx.framebuffer_status(fb_id) != g::FRAMEBUFFER_COMPLETE {
        ctx.set_error(g::INVALID_FRAMEBUFFER_OPERATION);
        return None;
    }
    let fb = ctx.framebuffers.get(&fb_id)?;
    let index = fb.read_buffer.checked_sub(g::COLOR_ATTACHMENT0)? as usize;
    let Some(att) = fb.colors.get(index).copied().flatten() else {
        ctx.set_error(g::INVALID_OPERATION);
        return None;
    };
    let (image, layer) = ctx.attachment_image(att)?;
    Some(ReadSource {
        image,
        layer,
        scale: (1.0, 1.0),
        opaque: false,
    })
}

impl ReadSource {
    /// The pixels x, y, width, height of an image on the card, brought here,
    /// and how far they moved.
    fn bring(&mut self, gpu: &Gpu, [x, y, w, h]: [i32; 4]) -> (i32, i32) {
        let image = &self.image;
        let side = |at: i32, n: i32, size: u32| {
            let end = at.saturating_add(n).clamp(0, size as i32);
            let start = at.clamp(0, end);
            (start as u32, (end - start) as u32)
        };
        let ((left, w), (bottom, h)) = (side(x, w, image.w), side(y, h, image.h));
        let part = (w > 0 && h > 0)
            .then(|| card::read(gpu, image, self.layer, [left, bottom, w, h]))
            .flatten();
        self.image = Arc::new(part.unwrap_or_else(|| Image::empty(e::RGBA8)));
        self.layer = 0;
        (left as i32, bottom as i32)
    }

    /// Texel at framebuffer pixel `(x, y)` (None outside).
    fn get(&self, x: i32, y: i32) -> Option<[f32; 4]> {
        let img = &self.image;
        let fw = (img.w as f32 / self.scale.0).round() as i32;
        let fh = (img.h as f32 / self.scale.1).round() as i32;
        if x < 0 || y < 0 || x >= fw || y >= fh {
            return None;
        }
        let ix = (((x as f32 + 0.5) * self.scale.0) as u32).min(img.w - 1);
        let iy = (((y as f32 + 0.5) * self.scale.1) as u32).min(img.h - 1);
        let mut c = raw_texel(img, ix, iy, self.layer);
        if self.opaque {
            c[3] = 1.0;
        }
        Some(c)
    }
}

/// Texel value as stored (sRGB *not* decoded: readPixels returns bytes).
fn raw_texel(img: &Image, x: u32, y: u32, z: u32) -> [f32; 4] {
    if img.format.srgb {
        let i = ((z as usize * img.h as usize + y as usize) * img.w as usize + x as usize) * 4;
        if let Texels::U8(b) = &img.data
            && let Some(px) = b.get(i..i + 4)
        {
            return [0, 1, 2, 3].map(|k| f32::from(px[k]) / 255.0);
        }
    }
    img.texel(x, y, z)
}

/// `readPixels`: packed bytes for the client view, or `None` (error, or
/// written into the PIXEL_PACK_BUFFER). `nums` = [x, y, w, h, format,
/// type, pack buffer offset or -1].
pub fn read_pixels(sh: &Realm, handle: u32, nums: &[f64]) -> Option<Vec<u8>> {
    let mut ctx = context(sh, handle)?;
    let n = |i: usize| nums.get(i).copied().unwrap_or(0.0);
    let (x, y, w, h) = (n(0) as i32, n(1) as i32, n(2) as i32, n(3) as i32);
    let (format, ty) = (n(4) as u32, n(5) as u32);
    let pbo_offset = n(6);
    if w < 0 || h < 0 {
        ctx.set_error(g::INVALID_VALUE);
        return None;
    }
    let mut src = read_source(&mut ctx)?;
    if src.image.samples > 1 {
        ctx.set_error(g::INVALID_OPERATION);
        return None;
    }
    let fmt = src.image.format;
    let allowed = if fmt.is_integer() {
        (format == e::RGBA_INTEGER
            && ty
                == if fmt.kind == tex::Kind::Int {
                    e::INT
                } else {
                    e::UNSIGNED_INT
                })
            || (format, ty) == fmt.read_format()
    } else {
        (format == e::RGBA && ty == e::UNSIGNED_BYTE)
            || (fmt.float && format == e::RGBA && ty == e::FLOAT)
            || (format, ty) == fmt.read_format()
            || (format == e::RGBA && ty == e::UNSIGNED_BYTE)
    };
    if !allowed {
        ctx.set_error(if tex::pixel_bytes(format, ty).is_none() {
            g::INVALID_ENUM
        } else {
            g::INVALID_OPERATION
        });
        return None;
    }
    let pack = ctx.state.pack;
    let (left, bottom) = match &ctx.gpu {
        Some(gpu) => src.bring(gpu, [x, y, w, h]),
        None => (0, 0),
    };
    let (x, y) = (x - left, y - bottom);
    let packed = tex::pack(w as u32, h as u32, format, ty, &pack, |col, row| {
        src.get(x + col as i32, y + row as i32).unwrap_or([0.0; 4])
    });
    let Some(bytes) = packed else {
        ctx.set_error(g::OUT_OF_MEMORY);
        return None;
    };
    if pbo_offset >= 0.0 {
        let pbo = ctx.state.pixel_pack_buffer;
        let ok = ctx.buffers.get_mut(&pbo).is_some_and(|b| {
            let at = pbo_offset as usize;
            if at + bytes.len() > b.data.len() {
                return false;
            }
            b.data[at..at + bytes.len()].copy_from_slice(&bytes);
            b.touch(at..at + bytes.len());
            true
        });
        if !ok {
            ctx.set_error(g::INVALID_OPERATION);
        }
        return None;
    }
    if ctx.state.pixel_pack_buffer != 0 {
        ctx.set_error(g::INVALID_OPERATION);
        return None;
    }
    Some(bytes)
}

/// A JS number as an `int` or `uint` slot (modulo 2³², like `ToInt32`).
fn int_slot(v: f64) -> f32 {
    if v.is_finite() {
        f32::from_bits(v.trunc().rem_euclid(4_294_967_296.0) as u32)
    } else {
        0.0
    }
}

/// The number in a slot of scalar type `ty`.
fn slot_number(slot: f32, ty: Base) -> f64 {
    match ty {
        Base::Float | Base::Bool => f64::from(slot),
        Base::UInt => f64::from(slot.to_bits()),
        _ => f64::from(slot.to_bits() as i32),
    }
}

/// Uniform kinds: 1–4 float, 5–8 int, 9–12 uint vectors; 13 mat2, 14
/// mat3, 15 mat4, 16 mat2x3, 17 mat3x2, 18 mat2x4, 19 mat4x2, 20 mat3x4,
/// 21 mat4x3. Flags: 0x100 transpose, 0x200 a `…v` call.
pub fn uniform(
    sh: &Realm,
    handle: u32,
    program_id: u32,
    offset: u32,
    kind: u32,
    values: &[f64],
) -> bool {
    let Some(mut ctx) = context(sh, handle) else {
        return false;
    };
    if ctx.state.program != program_id {
        ctx.set_error(g::INVALID_OPERATION);
        return false;
    }
    let transpose = kind & 0x100 != 0;
    let vector_form = kind & 0x200 != 0;
    let k = kind & 0xFF;
    let (cols, rows) = match k {
        1..=12 => (1, (k - 1) % 4 + 1),
        13 => (2, 2),
        14 => (3, 3),
        15 => (4, 4),
        16 => (2, 3),
        17 => (3, 2),
        18 => (2, 4),
        19 => (4, 2),
        20 => (3, 4),
        21 => (4, 3),
        _ => return false,
    };
    let slots = (cols * rows) as usize;
    let Some(program) = ctx.programs.get_mut(&program_id) else {
        return false;
    };
    let Some(info) = program.uniform_at(offset) else {
        return false;
    };
    let base = info.base;
    let at = offset as usize;
    let end = (info.offset + info.slots()) as usize;
    if base.slots() != slots && !(base.is_sampler() && slots == 1) {
        ctx.set_error(g::INVALID_OPERATION);
        return false;
    }
    let count = if vector_form || k >= 13 {
        if values.is_empty() || !values.len().is_multiple_of(slots) {
            ctx.set_error(g::INVALID_VALUE);
            return false;
        }
        values.len().min(end - at)
    } else {
        slots
    };
    // A setter of the declared type; `bool` takes any, samplers `1i`.
    let scalar = base.scalar();
    let fits = match k {
        5..=8 => scalar == Base::Int || base.is_sampler(),
        9..=12 => scalar == Base::UInt,
        _ => scalar == Base::Float,
    };
    if !fits && scalar != Base::Bool {
        ctx.set_error(g::INVALID_OPERATION);
        return false;
    }
    for e in 0..count / slots {
        for i in 0..slots {
            let src = if transpose && cols > 1 {
                let (c, r) = (i / rows as usize, i % rows as usize);
                e * slots + r * cols as usize + c
            } else {
                e * slots + i
            };
            let v = values.get(src).copied().unwrap_or(0.0);
            program.uniform_values[at + e * slots + i] = match scalar {
                Base::Bool => f32::from(u8::from(v != 0.0)),
                Base::Float => v as f32,
                _ => int_slot(v),
            };
        }
    }
    true
}

/// Handle one `call(handle, op, nums, strs)`.
pub fn call<'js>(
    sh: &Realm,
    js: &Ctx<'js>,
    handle: u32,
    opcode: u32,
    nums: &[f64],
    strs: &[String],
) -> Result<Value<'js>> {
    let Some(mut guard) = context(sh, handle) else {
        return Ok(null(js));
    };
    let ctx: &mut GlContext = &mut guard;
    let n = |i: usize| nums.get(i).copied().unwrap_or(0.0);
    let nu = |i: usize| n(i).max(0.0) as u32;
    let ni = |i: usize| n(i) as i32;
    let s = |i: usize| strs.get(i).map(String::as_str).unwrap_or("");
    let webgl2 = ctx.webgl2;
    if let op::DRAW | op::CLEAR | op::CLEAR_BUFFER | op::BLIT_FRAMEBUFFER = opcode {
        sh.pace.borrow_mut().draw(ctx.surface);
    }
    if needs_card(opcode) {
        board(sh, ctx);
    }
    Ok(match opcode {
        op::CREATE => {
            let id = ctx.next_id();
            match nu(0) {
                kind::BUFFER => {
                    ctx.buffers
                        .insert(id, Buffer::new(Vec::new(), g::STATIC_DRAW, 0));
                }
                kind::TEXTURE => {
                    ctx.textures.insert(id, Texture::new());
                }
                kind::PROGRAM => {
                    ctx.programs.insert(id, Program::new());
                }
                kind::FRAMEBUFFER => {
                    ctx.framebuffers.insert(id, Framebuffer::new());
                }
                kind::RENDERBUFFER => {
                    ctx.renderbuffers.insert(
                        id,
                        Renderbuffer {
                            width: 0,
                            height: 0,
                            format: e::RGBA4,
                            samples: 0,
                            image: None,
                        },
                    );
                }
                kind::VERTEX_ARRAY => {
                    ctx.vaos.insert(id, Default::default());
                }
                kind::SAMPLER => {
                    ctx.samplers.insert(id, SamplerObject::default());
                }
                kind::QUERY => {
                    ctx.queries.insert(
                        id,
                        Query {
                            target: 0,
                            result: 0,
                            active: false,
                        },
                    );
                }
                kind::TRANSFORM_FEEDBACK => {
                    ctx.transform_feedbacks.insert(id, TransformFeedback::new());
                }
                _ => return Ok(null(js)),
            }
            num(js, f64::from(id))
        }
        op::CREATE_SHADER => {
            let stage = match nu(0) {
                0x8B31 => Stage::Vertex,
                0x8B30 => Stage::Fragment,
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    return Ok(null(js));
                }
            };
            let id = ctx.next_id();
            ctx.shaders.insert(
                id,
                super::state::Shader {
                    stage,
                    source: String::new(),
                    compiled: None,
                    log: String::new(),
                    compile_attempted: false,
                },
            );
            num(js, f64::from(id))
        }
        op::DELETE => {
            delete_object(ctx, nu(0), nu(1));
            ctx.metered = true;
            undef(js)
        }
        op::IS_OBJECT => {
            let id = nu(1);
            let exists = match nu(0) {
                kind::BUFFER => ctx.buffers.get(&id).is_some_and(|b| b.kind != 0),
                kind::TEXTURE => ctx.textures.get(&id).is_some_and(|t| t.target != 0),
                kind::SHADER => ctx.shaders.contains_key(&id),
                kind::PROGRAM => ctx.programs.contains_key(&id),
                kind::FRAMEBUFFER => ctx.framebuffers.contains_key(&id),
                kind::RENDERBUFFER => ctx.renderbuffers.contains_key(&id),
                kind::VERTEX_ARRAY => ctx.vaos.contains_key(&id),
                kind::SAMPLER => ctx.samplers.contains_key(&id),
                kind::QUERY => ctx.queries.get(&id).is_some_and(|q| q.target != 0),
                kind::TRANSFORM_FEEDBACK => ctx.transform_feedbacks.contains_key(&id),
                _ => false,
            };
            boolean(js, exists)
        }
        op::BIND_BUFFER => {
            bind_buffer(ctx, nu(0), nu(1));
            undef(js)
        }
        op::BIND_TEXTURE => {
            let (target, id) = (nu(0), nu(1));
            let Some(dim) =
                dim_of_target(target).filter(|d| webgl2 || matches!(d, Dim::D2 | Dim::Cube))
            else {
                ctx.set_error(g::INVALID_ENUM);
                return Ok(undef(js));
            };
            if id != 0 {
                match ctx.textures.get_mut(&id) {
                    Some(t) if t.target == 0 || t.target == target => t.target = target,
                    Some(_) => {
                        ctx.set_error(g::INVALID_OPERATION);
                        return Ok(undef(js));
                    }
                    None => return Ok(undef(js)),
                }
            }
            let unit = ctx.state.texture_unit();
            ctx.state.texture_bindings[unit][dim.index()] = id;
            undef(js)
        }
        op::ACTIVE_TEXTURE => {
            let unit = n(0) - 33984.0;
            if !(0.0..TEXTURE_UNITS as f64).contains(&unit) {
                ctx.set_error(g::INVALID_ENUM);
            } else {
                ctx.state.active_texture = unit as u32;
            }
            undef(js)
        }
        op::TEX_PARAMETER => {
            let id = ctx.bound_texture(nu(0));
            let (pname, value) = (nu(1), n(2));
            match ctx.textures.get_mut(&id) {
                Some(t) => {
                    if !set_tex_param(t, pname, value, webgl2) {
                        ctx.set_error(g::INVALID_ENUM);
                    }
                }
                None => ctx.set_error(g::INVALID_OPERATION),
            }
            undef(js)
        }
        op::GENERATE_MIPMAP => {
            let target = nu(0);
            let id = ctx.bound_texture(target);
            let mut room = ctx.room();
            let mut too_large = false;
            let ok = ctx.textures.get_mut(&id).is_some_and(|t| {
                let base = t.base_level as usize;
                let Some(img) = t.level(t.base_level) else {
                    return false;
                };
                if img.format.is_integer()
                    || img.format.is_depth()
                    || img.format.channels == 0
                    || bc::block_bytes(img.format.internal).is_some()
                {
                    return false;
                }
                let max_levels = match t.immutable_levels {
                    Some(n) => n as usize,
                    None => (t.max_level as usize).saturating_add(1).min(16),
                };
                let mut levels: Vec<Arc<Image>> = t
                    .levels
                    .iter()
                    .take(base + 1)
                    .map(|l| l.clone().unwrap_or_else(|| img.clone()))
                    .collect();
                if !room.claim(img.bytes() / 3) {
                    too_large = true;
                    return true;
                }
                let is_3d = target == g::TEXTURE_3D;
                if img.card.is_some() {
                    let depth = if is_3d { img.d } else { 1 };
                    let smaller = img.w.max(img.h).max(depth).max(1).ilog2() as usize;
                    let count = smaller.min(max_levels.saturating_sub(base + 1));
                    t.levels.truncate(base + 1 + count);
                    card::mips(t, base, count, is_3d);
                    return true;
                }
                tex::generate_mipmaps(&mut levels, base, is_3d, max_levels);
                t.levels = levels.into_iter().map(Some).collect();
                true
            });
            if too_large {
                ctx.set_error(g::OUT_OF_MEMORY);
            }
            if !ok {
                ctx.set_error(g::INVALID_OPERATION);
            }
            undef(js)
        }
        op::SHADER_SOURCE => {
            if let Some(shader) = ctx.shaders.get_mut(&nu(0)) {
                shader.source = s(0).to_string();
            }
            undef(js)
        }
        op::COMPILE_SHADER => {
            if let Some(shader) = ctx.shaders.get_mut(&nu(0)) {
                let (compiled, log) = super::state::compile_shader(&shader.source, shader.stage);
                // A WebGL 1 context rejects `#version 300 es` shaders.
                let (compiled, log) = match compiled {
                    Some(c) if c.version == 300 && !webgl2 => (
                        None,
                        "ERROR: 0:1: '300' : version number not supported\n".to_string(),
                    ),
                    other => (other, log),
                };
                shader.compiled = compiled;
                shader.log = log;
                shader.compile_attempted = true;
            }
            undef(js)
        }
        op::GET_SHADER_PARAMETER => {
            let shader = ctx.shaders.get(&nu(0));
            match nu(1) {
                0x8B81 => boolean(js, shader.is_some_and(|s| s.compiled.is_some())),
                0x8B80 => boolean(js, false),
                0x8B4F => num(
                    js,
                    shader.map_or(0.0, |s| {
                        if s.stage == Stage::Vertex {
                            35633.0
                        } else {
                            35632.0
                        }
                    }),
                ),
                0x91B1 => boolean(js, true),
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    null(js)
                }
            }
        }
        op::GET_SHADER_INFO_LOG => string(
            js,
            &ctx.shaders
                .get(&nu(0))
                .map(|s| s.log.clone())
                .unwrap_or_default(),
        ),
        op::GET_SHADER_SOURCE => string(
            js,
            &ctx.shaders
                .get(&nu(0))
                .map(|s| s.source.clone())
                .unwrap_or_default(),
        ),
        op::ATTACH_SHADER => {
            let (program, shader) = (nu(0), nu(1));
            let stage = ctx.shaders.get(&shader).map(|s| s.stage);
            if let (Some(stage), Some(p)) = (stage, ctx.programs.get_mut(&program)) {
                let slot = match stage {
                    Stage::Vertex => &mut p.vs_shader,
                    Stage::Fragment => &mut p.fs_shader,
                };
                if *slot != 0 {
                    ctx.set_error(g::INVALID_OPERATION);
                } else {
                    *slot = shader;
                }
            }
            undef(js)
        }
        op::DETACH_SHADER => {
            let (program, shader) = (nu(0), nu(1));
            if let Some(p) = ctx.programs.get_mut(&program) {
                if p.vs_shader == shader {
                    p.vs_shader = 0;
                } else if p.fs_shader == shader {
                    p.fs_shader = 0;
                } else {
                    ctx.set_error(g::INVALID_OPERATION);
                }
            }
            undef(js)
        }
        op::BIND_ATTRIB_LOCATION => {
            if nu(1) as usize >= ATTRIB_SLOTS {
                ctx.set_error(g::INVALID_VALUE);
            } else if let Some(p) = ctx.programs.get_mut(&nu(0)) {
                p.bound_attribs.insert(s(0).to_string(), nu(1));
            }
            undef(js)
        }
        op::LINK_PROGRAM => {
            let id = nu(0);
            let (vs_shader, fs_shader) = ctx
                .programs
                .get(&id)
                .map_or((0, 0), |p| (p.vs_shader, p.fs_shader));
            let vs = ctx.shaders.get(&vs_shader).and_then(|s| s.compiled.clone());
            let fs = ctx.shaders.get(&fs_shader).and_then(|s| s.compiled.clone());
            if let Some(p) = ctx.programs.get_mut(&id) {
                p.vs = vs;
                p.fs = fs;
                if p.vs.is_none() || p.fs.is_none() {
                    p.linked = false;
                    p.link_attempted = true;
                    p.log = if p.vs.is_none() {
                        "vertex shader is missing or did not compile".to_string()
                    } else {
                        "fragment shader is missing or did not compile".to_string()
                    };
                } else {
                    super::state::link_program(p);
                    if let Some(gpu) = ctx.gpu.as_ref().filter(|_| p.linked) {
                        p.card = Some(card::link(gpu, p));
                    }
                }
            }
            undef(js)
        }
        op::GET_PROGRAM_PARAMETER => {
            let p = ctx.programs.get(&nu(0));
            match nu(1) {
                0x8B82 => boolean(js, p.is_some_and(|p| p.linked)),
                0x8B83 => boolean(js, p.is_some_and(|p| p.validated)),
                0x8B80 => boolean(js, false),
                0x91B1 => boolean(js, true),
                0x8B85 => num(
                    js,
                    p.map_or(0, |p| {
                        u32::from(p.vs_shader != 0) + u32::from(p.fs_shader != 0)
                    }) as f64,
                ),
                0x8B86 => num(js, p.map_or(0, |p| p.uniforms.len()) as f64),
                0x8B89 => num(js, p.map_or(0, |p| p.attributes.len()) as f64),
                0x8A36 if webgl2 => num(js, p.map_or(0, |p| p.blocks.len()) as f64),
                0x8C7F if webgl2 => num(js, p.map_or(g::INTERLEAVED_ATTRIBS, |p| p.tf_mode) as f64),
                0x8C83 if webgl2 => num(js, p.map_or(0, |p| p.tf_varyings.len()) as f64),
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    null(js)
                }
            }
        }
        op::GET_PROGRAM_INFO_LOG => string(
            js,
            &ctx.programs
                .get(&nu(0))
                .map(|p| p.log.clone())
                .unwrap_or_default(),
        ),
        op::GET_ATTACHED_SHADERS => {
            let ids: Vec<f64> = ctx.programs.get(&nu(0)).map_or_else(Vec::new, |p| {
                [p.vs_shader, p.fs_shader]
                    .into_iter()
                    .filter(|s| *s != 0)
                    .map(f64::from)
                    .collect()
            });
            array(js, &ids)?
        }
        op::GET_ACTIVE_ATTRIB => match ctx
            .programs
            .get(&nu(0))
            .and_then(|p| p.attributes.get(nu(1) as usize))
        {
            Some(attr) => {
                let a = Array::new(js.clone())?;
                a.set(0, attr.name.clone())?;
                a.set(1, f64::from(attr.size))?;
                a.set(2, f64::from(gl_type_of(attr.base)))?;
                a.into_value()
            }
            None => {
                ctx.set_error(g::INVALID_VALUE);
                null(js)
            }
        },
        op::GET_ACTIVE_UNIFORM => match ctx
            .programs
            .get(&nu(0))
            .and_then(|p| p.uniforms.get(nu(1) as usize))
        {
            Some(u) => {
                let a = Array::new(js.clone())?;
                a.set(0, u.name.clone())?;
                a.set(1, f64::from(u.size))?;
                a.set(2, f64::from(gl_type_of(u.base)))?;
                a.into_value()
            }
            None => {
                ctx.set_error(g::INVALID_VALUE);
                null(js)
            }
        },
        op::USE_PROGRAM => {
            let id = nu(0);
            if id == 0 || ctx.programs.get(&id).is_some_and(|p| p.linked) {
                ctx.state.program = id;
            } else {
                ctx.set_error(g::INVALID_OPERATION);
            }
            undef(js)
        }
        op::GET_ATTRIB_LOCATION => {
            let loc = ctx
                .programs
                .get(&nu(0))
                .and_then(|p| p.attributes.iter().find(|a| a.name == s(0)))
                .map_or(-1.0, |a| f64::from(a.location));
            num(js, loc)
        }
        op::GET_UNIFORM_LOCATION => match ctx
            .programs
            .get(&nu(0))
            .filter(|p| p.linked)
            .and_then(|p| p.uniform_location(s(0)))
        {
            Some(offset) => num(js, f64::from(offset)),
            None => null(js),
        },
        op::BIND_FRAMEBUFFER => {
            let (target, id) = (nu(0), nu(1));
            if id != 0 && !ctx.framebuffers.contains_key(&id) {
                return Ok(undef(js));
            }
            match target {
                g::FRAMEBUFFER => {
                    ctx.state.draw_framebuffer = id;
                    ctx.state.read_framebuffer = id;
                }
                g::DRAW_FRAMEBUFFER if webgl2 => ctx.state.draw_framebuffer = id,
                g::READ_FRAMEBUFFER if webgl2 => ctx.state.read_framebuffer = id,
                _ => ctx.set_error(g::INVALID_ENUM),
            }
            undef(js)
        }
        op::FRAMEBUFFER_TEXTURE => {
            // [target, attachment, textarget (0: layer form), texture, level, layer]
            let (target, attachment, textarget, id, level) = (nu(0), nu(1), nu(2), nu(3), nu(4));
            let layer = if textarget == 0 {
                nu(5)
            } else if (g::TEXTURE_CUBE_MAP_POSITIVE_X..=g::TEXTURE_CUBE_MAP_NEGATIVE_Z)
                .contains(&textarget)
            {
                textarget - g::TEXTURE_CUBE_MAP_POSITIVE_X
            } else {
                0
            };
            let att = (id != 0).then_some(Attachment::Texture { id, level, layer });
            if id != 0 && !ctx.textures.contains_key(&id) {
                ctx.set_error(g::INVALID_OPERATION);
            } else {
                attach(ctx, target, attachment, att);
            }
            undef(js)
        }
        op::FRAMEBUFFER_RENDERBUFFER => {
            let id = nu(2);
            let att = (id != 0).then_some(Attachment::Renderbuffer(id));
            attach(ctx, nu(0), nu(1), att);
            undef(js)
        }
        op::CHECK_FRAMEBUFFER_STATUS => match ctx.framebuffer_binding(nu(0)) {
            Some(id) => num(js, f64::from(ctx.framebuffer_status(id))),
            None => {
                ctx.set_error(g::INVALID_ENUM);
                num(js, 0.0)
            }
        },
        op::BIND_RENDERBUFFER => {
            if nu(0) != g::RENDERBUFFER {
                ctx.set_error(g::INVALID_ENUM);
            } else {
                ctx.state.renderbuffer = nu(1);
            }
            undef(js)
        }
        op::RENDERBUFFER_STORAGE => {
            // [target, samples, internalformat, width, height]
            let (samples, format, w, h) = (nu(1), nu(2), nu(3), nu(4));
            let format = if format == e::DEPTH_STENCIL {
                e::DEPTH24_STENCIL8
            } else {
                format
            };
            let id = ctx.state.renderbuffer;
            let Some(fmt) = tex::info(format)
                .filter(|f| f.renderable || f.float_renderable || f.is_depth() || f.has_stencil())
            else {
                ctx.set_error(g::INVALID_ENUM);
                return Ok(undef(js));
            };
            if w > MAX_TEXTURE_SIZE || h > MAX_TEXTURE_SIZE {
                ctx.set_error(g::INVALID_VALUE);
                return Ok(undef(js));
            }
            if samples > MAX_SAMPLES || samples > 0 && fmt.is_integer() {
                ctx.set_error(g::INVALID_OPERATION);
                return Ok(undef(js));
            }
            if !ctx.renderbuffers.contains_key(&id) {
                ctx.set_error(g::INVALID_OPERATION);
                return Ok(undef(js));
            }
            let samples = if samples > 0 {
                samples.next_power_of_two()
            } else {
                0
            };
            let texels = u64::from(w) * u64::from(h) * u64::from(samples.max(1));
            let mut room = ctx.room();
            let place = Place::of(ctx, None);
            let image = room
                .claim(texels * fmt.texel_bytes())
                .then(|| place.target(fmt, w, h, samples.max(1), false))
                .flatten();
            let Some(image) = image else {
                ctx.set_error(g::OUT_OF_MEMORY);
                return Ok(undef(js));
            };
            ctx.renderbuffers.insert(
                id,
                Renderbuffer {
                    width: w,
                    height: h,
                    format: nu(2),
                    samples,
                    image: Some(Arc::new(image)),
                },
            );
            undef(js)
        }
        op::ENABLE | op::DISABLE => {
            if !set_capability(ctx, nu(0), opcode == op::ENABLE) {
                ctx.set_error(g::INVALID_ENUM);
            }
            undef(js)
        }
        op::IS_ENABLED => {
            let st = &ctx.state;
            let on = match nu(0) {
                g::BLEND => st.blend,
                g::CULL_FACE => st.cull_face,
                g::DEPTH_TEST => st.depth_test,
                g::SCISSOR_TEST => st.scissor_test,
                g::STENCIL_TEST => st.stencil_test,
                g::DITHER => st.dither,
                g::POLYGON_OFFSET_FILL => st.polygon_offset_fill,
                g::SAMPLE_ALPHA_TO_COVERAGE => st.sample_alpha_to_coverage,
                g::SAMPLE_COVERAGE => st.sample_coverage,
                g::RASTERIZER_DISCARD if webgl2 => st.rasterizer_discard,
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    false
                }
            };
            boolean(js, on)
        }
        op::BLEND_COLOR => {
            ctx.state.blend_color =
                [n(0) as f32, n(1) as f32, n(2) as f32, n(3) as f32].map(|v| v.clamp(0.0, 1.0));
            undef(js)
        }
        op::BLEND_EQUATION => {
            let ok = |m: u32| {
                matches!(
                    m,
                    g::FUNC_ADD | g::FUNC_SUBTRACT | g::FUNC_REVERSE_SUBTRACT | g::MIN | g::MAX
                )
            };
            if ok(nu(0)) && ok(nu(1)) {
                ctx.state.blend_eq_rgb = nu(0);
                ctx.state.blend_eq_alpha = nu(1);
            } else {
                ctx.set_error(g::INVALID_ENUM);
            }
            undef(js)
        }
        op::BLEND_FUNC => {
            let factor = |f: u32| matches!(f, 0 | 1 | 0x300..=0x308 | 0x8001..=0x8004);
            let constant = |f: u32| match f {
                0x8001 | 0x8002 => 1,
                0x8003 | 0x8004 => 2,
                _ => 0,
            };
            if !(0..4).all(|i| factor(nu(i))) {
                ctx.set_error(g::INVALID_ENUM);
            } else if constant(nu(0)) | constant(nu(1)) == 3 {
                // Constant color and constant alpha do not go together.
                ctx.set_error(g::INVALID_OPERATION);
            } else {
                ctx.state.blend_src_rgb = nu(0);
                ctx.state.blend_dst_rgb = nu(1);
                ctx.state.blend_src_alpha = nu(2);
                ctx.state.blend_dst_alpha = nu(3);
            }
            undef(js)
        }
        op::CLEAR => {
            clear(ctx, nu(0));
            undef(js)
        }
        op::CLEAR_COLOR => {
            // (NaN is 0.)
            ctx.state.clear_color =
                [0, 1, 2, 3].map(|i| Some(n(i) as f32).filter(|v| !v.is_nan()).unwrap_or(0.0));
            undef(js)
        }
        op::CLEAR_DEPTH => {
            ctx.state.clear_depth = unit(n(0));
            undef(js)
        }
        op::CLEAR_STENCIL => {
            ctx.state.clear_stencil = ni(0);
            undef(js)
        }
        op::COLOR_MASK => {
            ctx.state.color_mask = [n(0) != 0.0, n(1) != 0.0, n(2) != 0.0, n(3) != 0.0];
            undef(js)
        }
        op::CULL_FACE => {
            match nu(0) {
                g::FRONT | g::BACK | g::FRONT_AND_BACK => ctx.state.cull_mode = nu(0),
                _ => ctx.set_error(g::INVALID_ENUM),
            }
            undef(js)
        }
        op::DEPTH_FUNC => {
            match nu(0) {
                g::NEVER..=g::ALWAYS => ctx.state.depth_func = nu(0),
                _ => ctx.set_error(g::INVALID_ENUM),
            }
            undef(js)
        }
        op::DEPTH_MASK => {
            ctx.state.depth_mask = n(0) != 0.0;
            undef(js)
        }
        op::DEPTH_RANGE => {
            if n(0) > n(1) {
                ctx.set_error(g::INVALID_OPERATION);
            } else {
                ctx.state.depth_range = [0, 1].map(|i| unit(n(i)));
            }
            undef(js)
        }
        op::FRONT_FACE => {
            match nu(0) {
                g::CW | g::CCW => ctx.state.front_face = nu(0),
                _ => ctx.set_error(g::INVALID_ENUM),
            }
            undef(js)
        }
        op::LINE_WIDTH => {
            if n(0) > 0.0 {
                ctx.state.line_width = n(0) as f32;
            } else {
                ctx.set_error(g::INVALID_VALUE);
            }
            undef(js)
        }
        op::PIXEL_STOREI => {
            let v = n(1);
            let st = &mut ctx.state;
            match nu(0) {
                0x0CF2..=0x0CF5 | 0x0D02..=0x0D05 | 0x806D | 0x806E if v < 0.0 => {
                    ctx.set_error(g::INVALID_VALUE);
                }
                0x9240 => st.unpack_flip_y = v != 0.0,
                0x9241 => st.unpack_premultiply = v != 0.0,
                0x9243 => st.unpack_colorspace = v as u32,
                0x0CF5 | 0x0D05 => {
                    if ![1.0, 2.0, 4.0, 8.0].contains(&v) {
                        ctx.set_error(g::INVALID_VALUE);
                    } else if nu(0) == 0x0CF5 {
                        st.unpack.alignment = v as u32;
                    } else {
                        st.pack.alignment = v as u32;
                    }
                }
                0x0CF2 if webgl2 => st.unpack.row_length = v as u32,
                0x806E if webgl2 => st.unpack.image_height = v as u32,
                0x0CF4 if webgl2 => st.unpack.skip_pixels = v as u32,
                0x0CF3 if webgl2 => st.unpack.skip_rows = v as u32,
                0x806D if webgl2 => st.unpack.skip_images = v as u32,
                0x0D02 if webgl2 => st.pack.row_length = v as u32,
                0x0D04 if webgl2 => st.pack.skip_pixels = v as u32,
                0x0D03 if webgl2 => st.pack.skip_rows = v as u32,
                _ => ctx.set_error(g::INVALID_ENUM),
            }
            undef(js)
        }
        op::POLYGON_OFFSET => {
            ctx.state.polygon_offset = [n(0) as f32, n(1) as f32];
            undef(js)
        }
        op::SCISSOR | op::VIEWPORT => {
            if n(2) < 0.0 || n(3) < 0.0 {
                ctx.set_error(g::INVALID_VALUE);
            } else {
                let r = [ni(0), ni(1), ni(2).min(32767), ni(3).min(32767)];
                if opcode == op::SCISSOR {
                    ctx.state.scissor = r;
                } else {
                    ctx.state.viewport = r;
                }
            }
            undef(js)
        }
        op::STENCIL_FUNC | op::STENCIL_MASK | op::STENCIL_OP if faces(nu(0)).is_empty() => {
            ctx.set_error(g::INVALID_ENUM);
            undef(js)
        }
        op::STENCIL_FUNC if !(g::NEVER..=g::ALWAYS).contains(&nu(1)) => {
            ctx.set_error(g::INVALID_ENUM);
            undef(js)
        }
        op::STENCIL_OP if !(1..4).all(|i| stencil_action(nu(i))) => {
            ctx.set_error(g::INVALID_ENUM);
            undef(js)
        }
        op::STENCIL_FUNC => {
            for &f in faces(nu(0)) {
                let face = &mut ctx.state.stencil[f];
                face.func = nu(1);
                face.reference = ni(2);
                face.value_mask = n(3) as i64 as u32;
            }
            undef(js)
        }
        op::STENCIL_MASK => {
            for &f in faces(nu(0)) {
                ctx.state.stencil[f].write_mask = n(1) as i64 as u32;
            }
            undef(js)
        }
        op::STENCIL_OP => {
            for &f in faces(nu(0)) {
                let face = &mut ctx.state.stencil[f];
                face.fail = nu(1);
                face.zfail = nu(2);
                face.zpass = nu(3);
            }
            undef(js)
        }
        op::GET_ERROR => {
            let error = ctx.error;
            ctx.error = g::NO_ERROR;
            num(js, f64::from(error))
        }
        op::SET_ERROR => {
            ctx.set_error(nu(0));
            undef(js)
        }
        op::DRAWING_BUFFER_STORAGE => boolean(js, ctx.storage(nu(0), nu(1), nu(2))),
        op::HINT => {
            match nu(0) {
                _ if !(0x1100..=0x1102).contains(&nu(1)) => ctx.set_error(g::INVALID_ENUM),
                0x8192 => ctx.state.generate_mipmap_hint = nu(1),
                0x8B8B if webgl2 || ctx.extensions.contains("OES_standard_derivatives") => {
                    ctx.state.derivative_hint = nu(1);
                }
                _ => ctx.set_error(g::INVALID_ENUM),
            }
            undef(js)
        }
        op::SAMPLE_COVERAGE => {
            ctx.state.sample_coverage_value = [n(0) as f32, n(1) as f32];
            undef(js)
        }
        op::VERTEX_ATTRIB_POINTER => {
            // [index, size, type, normalized, stride, offset, integer]
            let index = nu(0) as usize;
            let (size, ty, stride, offset) = (nu(1), nu(2), ni(3 + 1), n(5));
            if index >= ATTRIB_SLOTS
                || !(1..=4).contains(&size)
                || !(0..=255).contains(&stride)
                || offset < 0.0
            {
                ctx.set_error(g::INVALID_VALUE);
                return Ok(undef(js));
            }
            if ctx.state.array_buffer == 0 && offset != 0.0 {
                ctx.set_error(g::INVALID_OPERATION);
                return Ok(undef(js));
            }
            let buffer = ctx.state.array_buffer;
            ctx.vao_mut().pointers[index] = Some(AttribPointer {
                buffer,
                size,
                ty,
                normalized: n(3) != 0.0,
                integer: n(6) != 0.0,
                stride,
                offset: offset as i64,
            });
            undef(js)
        }
        op::ENABLE_VERTEX_ATTRIB_ARRAY => {
            let index = nu(0) as usize;
            if index < ATTRIB_SLOTS {
                ctx.vao_mut().enabled[index] = n(1) != 0.0;
            } else {
                ctx.set_error(g::INVALID_VALUE);
            }
            undef(js)
        }
        op::VERTEX_ATTRIB => {
            let index = nu(0) as usize;
            if index < ATTRIB_SLOTS {
                let v = [n(2), n(3), n(4), n(5)];
                ctx.state.attrib_values[index] = match nu(1) {
                    0 => v.map(|v| v as f32),
                    _ => v.map(int_slot),
                };
                ctx.state.attrib_value_types[index] = nu(1) as u8;
            } else {
                ctx.set_error(g::INVALID_VALUE);
            }
            undef(js)
        }
        op::DRAW => {
            // [mode, first, count, index type (0: arrays), offset, instances]
            let (mode, first, count, ty, offset, instances) =
                (nu(0), n(1), n(2), nu(3), n(4), n(5));
            if mode > g::TRIANGLE_FAN {
                ctx.set_error(g::INVALID_ENUM);
            } else if first < 0.0 || count < 0.0 || offset < 0.0 || instances < 0.0 {
                ctx.set_error(g::INVALID_VALUE);
            } else if count > 0.0 && instances > 0.0 {
                let elements = (ty != 0).then_some((ty, offset as u64));
                if let Some((t, off)) = elements {
                    let size = match t {
                        0x1401 => 1,
                        0x1403 => 2,
                        0x1405 => 4,
                        _ => 0,
                    };
                    if size == 0 {
                        ctx.set_error(g::INVALID_ENUM);
                        return Ok(undef(js));
                    }
                    if off % size != 0 {
                        ctx.set_error(g::INVALID_OPERATION);
                        return Ok(undef(js));
                    }
                }
                draw(
                    ctx,
                    DrawCall {
                        mode,
                        first: first as i32,
                        count: count as i32,
                        elements,
                        instances: instances as u32,
                        draw_id: ni(6),
                    },
                );
            }
            undef(js)
        }
        op::GET_PARAMETER => get_parameter(js, ctx, nu(0))?,
        op::GET_EXTENSION => {
            let list = if webgl2 { EXTENSIONS_2 } else { EXTENSIONS_1 };
            let name = list.iter().find(|x| x.eq_ignore_ascii_case(s(0))).copied();
            if let Some(name) = name {
                ctx.extensions.insert(name.to_string());
                string(js, name)
            } else {
                null(js)
            }
        }
        op::GET_SUPPORTED_EXTENSIONS => {
            let a = Array::new(js.clone())?;
            for (i, name) in (if webgl2 { EXTENSIONS_2 } else { EXTENSIONS_1 })
                .iter()
                .enumerate()
            {
                a.set(i, *name)?;
            }
            a.into_value()
        }
        op::GET_SHADER_PRECISION_FORMAT => {
            // Chrome's answers (desktop ANGLE): every float precision is
            // IEEE single (the VM computes in f32), every int 32-bit.
            let (range_min, range_max, bits) = match (nu(0), nu(1)) {
                (0x8B30 | 0x8B31, 0x8DF0..=0x8DF2) => (127.0, 127.0, 23.0),
                (0x8B30 | 0x8B31, 0x8DF3..=0x8DF5) => (31.0, 30.0, 0.0),
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    return Ok(null(js));
                }
            };
            array(js, &[range_min, range_max, bits])?
        }
        op::GET_TEX_PARAMETER => {
            let id = ctx.bound_texture(nu(0));
            let Some(t) = ctx.textures.get(&id) else {
                ctx.set_error(g::INVALID_OPERATION);
                return Ok(null(js));
            };
            match nu(1) {
                g::TEXTURE_MIN_FILTER => num(js, f64::from(t.min_filter)),
                g::TEXTURE_MAG_FILTER => num(js, f64::from(t.mag_filter)),
                g::TEXTURE_WRAP_S => num(js, f64::from(t.wrap[0])),
                g::TEXTURE_WRAP_T => num(js, f64::from(t.wrap[1])),
                g::TEXTURE_WRAP_R if webgl2 => num(js, f64::from(t.wrap[2])),
                g::TEXTURE_MIN_LOD if webgl2 => num(js, f64::from(t.min_lod)),
                g::TEXTURE_MAX_LOD if webgl2 => num(js, f64::from(t.max_lod)),
                g::TEXTURE_BASE_LEVEL if webgl2 => num(js, f64::from(t.base_level)),
                g::TEXTURE_MAX_LEVEL if webgl2 => num(js, f64::from(t.max_level)),
                g::TEXTURE_COMPARE_MODE if webgl2 => num(js, f64::from(t.compare_mode)),
                g::TEXTURE_COMPARE_FUNC if webgl2 => num(js, f64::from(t.compare_func)),
                g::TEXTURE_IMMUTABLE_FORMAT if webgl2 => boolean(js, t.immutable_levels.is_some()),
                g::TEXTURE_IMMUTABLE_LEVELS if webgl2 => {
                    num(js, f64::from(t.immutable_levels.unwrap_or(0)))
                }
                g::TEXTURE_MAX_ANISOTROPY_EXT
                    if ctx.extensions.contains("EXT_texture_filter_anisotropic") =>
                {
                    num(js, f64::from(t.max_anisotropy))
                }
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    null(js)
                }
            }
        }
        op::GET_RENDERBUFFER_PARAMETER => {
            let Some(rb) = ctx.renderbuffers.get(&ctx.state.renderbuffer) else {
                ctx.set_error(g::INVALID_OPERATION);
                return Ok(null(js));
            };
            let bits = tex::info(rb.format).map(|f| f.bits).unwrap_or([0; 6]);
            let v = match nu(0) {
                0x8D42 => rb.width,
                0x8D43 => rb.height,
                0x8D44 => rb.format,
                0x8D50 => u32::from(bits[0]),
                0x8D51 => u32::from(bits[1]),
                0x8D52 => u32::from(bits[2]),
                0x8D53 => u32::from(bits[3]),
                0x8D54 => u32::from(bits[4]),
                0x8D55 => u32::from(bits[5]),
                0x8CAB if webgl2 => rb.samples,
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    return Ok(null(js));
                }
            };
            num(js, f64::from(v))
        }
        op::VALIDATE_PROGRAM => {
            if let Some(p) = ctx.programs.get_mut(&nu(0)) {
                p.validated = p.linked;
            }
            undef(js)
        }
        op::GET_UNIFORM => {
            let Some(p) = ctx.programs.get(&nu(0)) else {
                return Ok(null(js));
            };
            let at = nu(1);
            match p.uniform_at(at) {
                Some(u) => {
                    let n = u.base.slots();
                    let mut out = vec![f64::from(gl_type_of(u.base))];
                    for i in 0..n {
                        let slot = p.uniform_values.get(at as usize + i);
                        out.push(slot_number(slot.copied().unwrap_or(0.0), u.base.scalar()));
                    }
                    array(js, &out)?
                }
                None => null(js),
            }
        }
        op::GET_VERTEX_ATTRIB => {
            let index = nu(0) as usize;
            if index >= ATTRIB_SLOTS {
                ctx.set_error(g::INVALID_VALUE);
                return Ok(null(js));
            }
            let vao = ctx.vao();
            let ptr = vao.pointers[index];
            match nu(1) {
                0x889F => num(js, f64::from(ptr.map_or(0, |p| p.buffer))),
                0x8622 => boolean(js, vao.enabled[index]),
                0x8623 => num(js, f64::from(ptr.map_or(4, |p| p.size))),
                0x8624 => num(js, f64::from(ptr.map_or(0, |p| p.stride))),
                0x8625 => num(js, f64::from(ptr.map_or(0x1406, |p| p.ty))),
                0x886A => boolean(js, ptr.is_some_and(|p| p.normalized)),
                0x88FD if webgl2 => boolean(js, ptr.is_some_and(|p| p.integer)),
                0x88FE if webgl2 => num(js, f64::from(vao.divisors[index])),
                0x8626 => {
                    let ty = match ctx.state.attrib_value_types[index] {
                        0 => Base::Float,
                        1 => Base::Int,
                        _ => Base::UInt,
                    };
                    let v = ctx.state.attrib_values[index].map(|v| slot_number(v, ty));
                    array(
                        js,
                        &[
                            v[0],
                            v[1],
                            v[2],
                            v[3],
                            f64::from(ctx.state.attrib_value_types[index]),
                        ],
                    )?
                }
                0x8645 => num(js, ptr.map_or(0, |p| p.offset) as f64),
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    null(js)
                }
            }
        }
        op::BIND_VERTEX_ARRAY => {
            let id = nu(0);
            if id == 0 || ctx.vaos.contains_key(&id) {
                ctx.state.vao = id;
            } else {
                ctx.set_error(g::INVALID_OPERATION);
            }
            undef(js)
        }
        op::VERTEX_ATTRIB_DIVISOR => {
            let index = nu(0) as usize;
            if index < ATTRIB_SLOTS {
                ctx.vao_mut().divisors[index] = nu(1);
            } else {
                ctx.set_error(g::INVALID_VALUE);
            }
            undef(js)
        }
        op::DRAW_BUFFERS => {
            let list: Vec<u32> = nums.iter().map(|v| *v as u32).collect();
            let fb_id = ctx.state.draw_framebuffer;
            if fb_id == 0 {
                if list.len() != 1 || !matches!(list[0], g::BACK | g::NONE) {
                    ctx.set_error(g::INVALID_OPERATION);
                } else {
                    ctx.state.default_draw_buffer = list[0];
                }
            } else if list.len() > DRAW_BUFFERS {
                ctx.set_error(g::INVALID_VALUE);
            } else if list
                .iter()
                .enumerate()
                .any(|(i, b)| *b != g::NONE && *b != g::COLOR_ATTACHMENT0 + i as u32)
            {
                ctx.set_error(g::INVALID_OPERATION);
            } else if let Some(fb) = ctx.framebuffers.get_mut(&fb_id) {
                fb.draw_buffers = [g::NONE; DRAW_BUFFERS];
                fb.draw_buffers[..list.len()].copy_from_slice(&list);
            }
            undef(js)
        }
        op::BIND_BUFFER_RANGE => {
            // [target, index, buffer, offset, size (0: base)]
            let (target, index, buffer) = (nu(0), nu(1) as usize, nu(2));
            let binding = IndexedBinding {
                buffer,
                offset: n(3).max(0.0) as u64,
                size: n(4).max(0.0) as u64,
            };
            match target {
                g::UNIFORM_BUFFER if index < UNIFORM_BINDINGS => {
                    if !binding.offset.is_multiple_of(256) {
                        ctx.set_error(g::INVALID_VALUE);
                        return Ok(undef(js));
                    }
                    ctx.state.uniform_bindings[index] = binding;
                    ctx.state.uniform_buffer = buffer;
                }
                g::TRANSFORM_FEEDBACK_BUFFER if index < super::state::TF_BINDINGS => {
                    let tf = ctx.state.transform_feedback;
                    if let Some(t) = ctx.transform_feedbacks.get_mut(&tf) {
                        t.bindings[index] = binding;
                    }
                    ctx.state.transform_feedback_buffer = buffer;
                }
                g::UNIFORM_BUFFER | g::TRANSFORM_FEEDBACK_BUFFER => ctx.set_error(g::INVALID_VALUE),
                _ => ctx.set_error(g::INVALID_ENUM),
            }
            if let Some(b) = ctx.buffers.get_mut(&buffer)
                && b.kind == 0
            {
                b.kind = 2;
            }
            undef(js)
        }
        op::GET_UNIFORM_BLOCK_INDEX => {
            let index = ctx
                .programs
                .get(&nu(0))
                .and_then(|p| p.blocks.iter().position(|b| b.name == s(0)));
            num(js, index.map_or(INVALID_INDEX, |i| i as f64))
        }
        op::UNIFORM_BLOCK_BINDING => {
            let (index, binding) = (nu(1) as usize, nu(2));
            match ctx
                .programs
                .get_mut(&nu(0))
                .and_then(|p| p.blocks.get_mut(index))
            {
                Some(b) if (binding as usize) < UNIFORM_BINDINGS => b.binding = binding,
                _ => ctx.set_error(g::INVALID_VALUE),
            }
            undef(js)
        }
        op::GET_ACTIVE_UNIFORM_BLOCK_PARAMETER => {
            let Some(b) = ctx
                .programs
                .get(&nu(0))
                .and_then(|p| p.blocks.get(nu(1) as usize))
            else {
                ctx.set_error(g::INVALID_VALUE);
                return Ok(null(js));
            };
            match nu(2) {
                0x8A3F => num(js, f64::from(b.binding)),
                0x8A40 => num(js, f64::from(b.size)),
                0x8A42 => num(js, b.members.len() as f64),
                0x8A43 => {
                    let v: Vec<f64> = b.members.iter().map(|m| f64::from(*m)).collect();
                    array(js, &v)?
                }
                0x8A44 => boolean(js, b.vertex),
                0x8A46 => boolean(js, b.fragment),
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    null(js)
                }
            }
        }
        op::GET_ACTIVE_UNIFORM_BLOCK_NAME => match ctx
            .programs
            .get(&nu(0))
            .and_then(|p| p.blocks.get(nu(1) as usize))
        {
            Some(b) => string(js, &b.name),
            None => {
                ctx.set_error(g::INVALID_VALUE);
                null(js)
            }
        },
        op::GET_UNIFORM_INDICES => {
            let Some(p) = ctx.programs.get(&nu(0)) else {
                return Ok(null(js));
            };
            let v: Vec<f64> = strs
                .iter()
                .map(|name| {
                    p.uniform_lookup
                        .get(name)
                        .map_or(INVALID_INDEX, |i| f64::from(*i))
                })
                .collect();
            array(js, &v)?
        }
        op::GET_ACTIVE_UNIFORMS => {
            let Some(p) = ctx.programs.get(&nu(0)) else {
                return Ok(null(js));
            };
            let pname = nu(1);
            let mut v = Vec::new();
            for idx in nums.iter().skip(2) {
                let Some(u) = p.uniforms.get(*idx as usize) else {
                    ctx.set_error(g::INVALID_VALUE);
                    return Ok(null(js));
                };
                let in_block = u.block.is_some();
                v.push(match pname {
                    0x8A37 => f64::from(gl_type_of(u.base)),
                    0x8A38 => f64::from(u.size),
                    0x8A3A => u.block.map_or(-1.0, f64::from),
                    0x8A3B => {
                        if in_block {
                            f64::from(u.block_offset)
                        } else {
                            -1.0
                        }
                    }
                    0x8A3C => {
                        if in_block {
                            f64::from(u.array_stride)
                        } else {
                            -1.0
                        }
                    }
                    0x8A3D => {
                        if in_block {
                            f64::from(u.matrix_stride)
                        } else {
                            -1.0
                        }
                    }
                    0x8A3E => 0.0,
                    _ => {
                        ctx.set_error(g::INVALID_ENUM);
                        return Ok(null(js));
                    }
                });
            }
            array(js, &v)?
        }
        op::TEX_STORAGE => {
            tex_storage(ctx, nu(0), nu(1), nu(2), nu(3), nu(4), nu(5));
            undef(js)
        }
        op::BIND_SAMPLER => {
            let unit = nu(0) as usize;
            if unit >= TEXTURE_UNITS {
                ctx.set_error(g::INVALID_VALUE);
            } else {
                ctx.state.sampler_bindings[unit] = nu(1);
            }
            undef(js)
        }
        op::SAMPLER_PARAMETER => {
            let (pname, value) = (nu(1), n(2));
            match ctx.samplers.get_mut(&nu(0)) {
                Some(so) => {
                    let mut t = Texture::new();
                    copy_sampler_into(so, &mut t);
                    if set_tex_param(&mut t, pname, value, true)
                        && !matches!(pname, g::TEXTURE_BASE_LEVEL | g::TEXTURE_MAX_LEVEL)
                    {
                        copy_texture_into(&t, so);
                    } else {
                        ctx.set_error(g::INVALID_ENUM);
                    }
                }
                None => ctx.set_error(g::INVALID_OPERATION),
            }
            undef(js)
        }
        op::GET_SAMPLER_PARAMETER => {
            let Some(so) = ctx.samplers.get(&nu(0)) else {
                ctx.set_error(g::INVALID_OPERATION);
                return Ok(null(js));
            };
            match nu(1) {
                g::TEXTURE_MIN_FILTER => num(js, f64::from(so.min_filter)),
                g::TEXTURE_MAG_FILTER => num(js, f64::from(so.mag_filter)),
                g::TEXTURE_WRAP_S => num(js, f64::from(so.wrap[0])),
                g::TEXTURE_WRAP_T => num(js, f64::from(so.wrap[1])),
                g::TEXTURE_WRAP_R => num(js, f64::from(so.wrap[2])),
                g::TEXTURE_MIN_LOD => num(js, f64::from(so.min_lod)),
                g::TEXTURE_MAX_LOD => num(js, f64::from(so.max_lod)),
                g::TEXTURE_COMPARE_MODE => num(js, f64::from(so.compare_mode)),
                g::TEXTURE_COMPARE_FUNC => num(js, f64::from(so.compare_func)),
                g::TEXTURE_MAX_ANISOTROPY_EXT => num(js, f64::from(so.max_anisotropy)),
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    null(js)
                }
            }
        }
        op::BEGIN_QUERY => {
            let (target, id) = (nu(0), nu(1));
            if !matches!(
                target,
                g::ANY_SAMPLES_PASSED
                    | g::ANY_SAMPLES_PASSED_CONSERVATIVE
                    | g::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN
            ) {
                ctx.set_error(g::INVALID_ENUM);
                return Ok(undef(js));
            }
            let busy = ctx.active_queries.contains_key(&target);
            match ctx.queries.get_mut(&id) {
                Some(q) if !busy && !q.active && (q.target == 0 || q.target == target) => {
                    q.target = target;
                    q.result = 0;
                    q.active = true;
                    ctx.active_queries.insert(target, id);
                    if target != g::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN {
                        card::query(ctx, id, true);
                    }
                }
                _ => ctx.set_error(g::INVALID_OPERATION),
            }
            undef(js)
        }
        op::END_QUERY => {
            match ctx.active_queries.remove(&nu(0)) {
                Some(id) => {
                    if let Some(q) = ctx.queries.get_mut(&id) {
                        q.active = false;
                    }
                    if nu(0) != g::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN {
                        card::query(ctx, id, false);
                    }
                }
                None => ctx.set_error(g::INVALID_OPERATION),
            }
            undef(js)
        }
        op::GET_QUERY_RESULT => match ctx.queries.get(&nu(0)) {
            Some(q) if q.target == g::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN => {
                num(js, q.result as f64)
            }
            Some(q) => {
                let counted = ctx.gpu.as_ref().map(|gpu| {
                    gpu.flush();
                    gpu.card.count(nu(0), true).unwrap_or(0)
                });
                num(js, f64::from(u8::from(counted.unwrap_or(q.result) > 0)))
            }
            None => null(js),
        },
        op::GET_QUERY => match ctx.active_queries.get(&nu(0)) {
            Some(id) => num(js, f64::from(*id)),
            None => null(js),
        },
        op::COPY_BUFFER_SUB_DATA => {
            // [readTarget, writeTarget, readOffset, writeOffset, size]
            let (Some(src), Some(dst)) = (target_buffer(ctx, nu(0)), target_buffer(ctx, nu(1)))
            else {
                return Ok(undef(js));
            };
            let (ro, wo, size) = (
                n(2).max(0.0) as usize,
                n(3).max(0.0) as usize,
                n(4).max(0.0) as usize,
            );
            let data = ctx
                .buffers
                .get(&src)
                .and_then(|b| b.data.get(ro..ro + size).map(<[u8]>::to_vec));
            let ok = data.is_some_and(|data| {
                ctx.buffers
                    .get_mut(&dst)
                    .is_some_and(|b| match b.data.get_mut(wo..wo + size) {
                        Some(d) => {
                            d.copy_from_slice(&data);
                            b.touch(wo..wo + size);
                            true
                        }
                        None => false,
                    })
            });
            if !ok || (src == dst && ro < wo + size && wo < ro + size) {
                ctx.set_error(g::INVALID_VALUE);
            }
            undef(js)
        }
        op::BLIT_FRAMEBUFFER => {
            let r: Vec<i32> = (0..8).map(ni).collect();
            blit(
                ctx,
                [r[0], r[1], r[2], r[3]],
                [r[4], r[5], r[6], r[7]],
                nu(8),
                nu(9),
            );
            undef(js)
        }
        op::CLEAR_BUFFER => {
            clear_buffer(ctx, nu(0), ni(1), nu(2), [n(3), n(4), n(5), n(6)]);
            undef(js)
        }
        op::READ_BUFFER => {
            let src = nu(0);
            let fb_id = ctx.state.read_framebuffer;
            if fb_id == 0 {
                if matches!(src, g::BACK | g::NONE) {
                    ctx.state.default_read_buffer = src;
                } else {
                    ctx.set_error(g::INVALID_OPERATION);
                }
            } else if src == g::NONE
                || (g::COLOR_ATTACHMENT0..g::COLOR_ATTACHMENT0 + DRAW_BUFFERS as u32).contains(&src)
            {
                if let Some(fb) = ctx.framebuffers.get_mut(&fb_id) {
                    fb.read_buffer = src;
                }
            } else {
                ctx.set_error(g::INVALID_OPERATION);
            }
            undef(js)
        }
        op::GET_FRAG_DATA_LOCATION => {
            let loc = ctx
                .programs
                .get(&nu(0))
                .and_then(|p| p.frag_outputs.iter().find(|(name, _)| name == s(0)))
                .map_or(-1.0, |(_, l)| f64::from(*l));
            num(js, loc)
        }
        op::GET_INDEXED_PARAMETER => {
            let (target, index) = (nu(0), nu(1) as usize);
            let binding = match target {
                0x8A28..=0x8A2A => ctx.state.uniform_bindings.get(index).copied(),
                0x8C8F | 0x8C84 | 0x8C85 => {
                    let tf = ctx.state.transform_feedback;
                    ctx.transform_feedbacks
                        .get(&tf)
                        .and_then(|t| t.bindings.get(index).copied())
                }
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    return Ok(null(js));
                }
            };
            let Some(b) = binding else {
                ctx.set_error(g::INVALID_VALUE);
                return Ok(null(js));
            };
            match target {
                0x8A28 | 0x8C8F => num(js, f64::from(b.buffer)),
                0x8A29 | 0x8C84 => num(js, b.offset as f64),
                _ => num(js, b.size as f64),
            }
        }
        op::GET_INTERNALFORMAT_PARAMETER => {
            // [target, internalformat, pname]
            if nu(0) != g::RENDERBUFFER || nu(2) != 0x80A9 {
                ctx.set_error(g::INVALID_ENUM);
                return Ok(null(js));
            }
            match tex::info(nu(1)) {
                Some(f) if f.is_integer() => array(js, &[])?,
                Some(f)
                    if f.renderable
                        || f.is_depth()
                        || f.has_stencil()
                        || (f.float_renderable
                            && ctx.extensions.contains("EXT_color_buffer_float")) =>
                {
                    array(js, &[f64::from(MAX_SAMPLES), 4.0, 2.0, 1.0])?
                }
                Some(_) => array(js, &[])?,
                None => {
                    ctx.set_error(g::INVALID_ENUM);
                    null(js)
                }
            }
        }
        op::GET_FRAMEBUFFER_ATTACHMENT_PARAMETER => {
            framebuffer_attachment_parameter(js, ctx, nu(0), nu(1), nu(2))?
        }
        op::GET_BUFFER_PARAMETER => {
            let Some(id) = target_buffer(ctx, nu(0)) else {
                return Ok(null(js));
            };
            let b = ctx.buffers.get(&id);
            match nu(1) {
                0x8764 => num(js, b.map_or(0, |b| b.data.len()) as f64),
                0x8765 => num(js, f64::from(b.map_or(g::STATIC_DRAW, |b| b.usage))),
                _ => {
                    ctx.set_error(g::INVALID_ENUM);
                    null(js)
                }
            }
        }
        op::COPY_TEX_IMAGE => {
            copy_tex_image(ctx, nums);
            undef(js)
        }
        op::BIND_TRANSFORM_FEEDBACK => {
            let id = nu(1);
            if ctx
                .transform_feedbacks
                .get(&ctx.state.transform_feedback)
                .is_some_and(|t| t.active && !t.paused)
            {
                ctx.set_error(g::INVALID_OPERATION);
            } else if ctx.transform_feedbacks.contains_key(&id) {
                ctx.state.transform_feedback = id;
            }
            undef(js)
        }
        op::BEGIN_TRANSFORM_FEEDBACK => {
            let mode = nu(0);
            let program = ctx.state.program;
            let targets = ctx.programs.get(&program).map_or(0, |p| {
                if p.tf_mode == g::SEPARATE_ATTRIBS {
                    p.tf_items.len()
                } else {
                    p.tf_items.len().min(1)
                }
            });
            let ok_program = targets > 0;
            let tf = ctx.state.transform_feedback;
            match ctx.transform_feedbacks.get_mut(&tf) {
                Some(t)
                    if !t.active
                        && ok_program
                        && matches!(mode, g::POINTS | g::LINES | g::TRIANGLES)
                        && t.bindings[..targets].iter().all(|b| b.buffer != 0) =>
                {
                    t.active = true;
                    t.paused = false;
                    t.primitive_mode = mode;
                    t.written = [0; super::state::TF_BINDINGS];
                    t.program = program;
                }
                _ => ctx.set_error(g::INVALID_OPERATION),
            }
            undef(js)
        }
        op::END_TRANSFORM_FEEDBACK => {
            let tf = ctx.state.transform_feedback;
            match ctx.transform_feedbacks.get_mut(&tf) {
                Some(t) if t.active => {
                    t.active = false;
                    t.paused = false;
                }
                _ => ctx.set_error(g::INVALID_OPERATION),
            }
            undef(js)
        }
        op::PAUSE_TRANSFORM_FEEDBACK => {
            let tf = ctx.state.transform_feedback;
            let pause = n(0) != 0.0;
            match ctx.transform_feedbacks.get_mut(&tf) {
                Some(t) if t.active && t.paused != pause => t.paused = pause,
                _ => ctx.set_error(g::INVALID_OPERATION),
            }
            undef(js)
        }
        op::TRANSFORM_FEEDBACK_VARYINGS => {
            if let Some(p) = ctx.programs.get_mut(&nu(0)) {
                p.tf_varyings_pending = (strs.to_vec(), nu(1));
            }
            undef(js)
        }
        op::GET_TRANSFORM_FEEDBACK_VARYING => {
            let Some(p) = ctx.programs.get(&nu(0)) else {
                return Ok(null(js));
            };
            let Some(name) = p.tf_varyings.get(nu(1) as usize) else {
                ctx.set_error(g::INVALID_VALUE);
                return Ok(null(js));
            };
            let (size, ty) = match name.as_str() {
                "gl_Position" => (1, 0x8B52),
                "gl_PointSize" => (1, 0x1406),
                _ => {
                    p.vs.as_ref()
                        .and_then(|vs| vs.varyings.iter().find(|v| &v.name == name))
                        .map_or((1, 0), |v| (v.ty.array.max(1), gl_type_of(v.ty.base)))
                }
            };
            let a = Array::new(js.clone())?;
            a.set(0, name.clone())?;
            a.set(1, f64::from(size))?;
            a.set(2, f64::from(ty))?;
            a.into_value()
        }
        _ => null(js),
    })
}

fn faces(face: u32) -> &'static [usize] {
    match face {
        g::FRONT => &[0],
        g::BACK => &[1],
        g::FRONT_AND_BACK => &[0, 1],
        _ => &[],
    }
}

fn stencil_action(action: u32) -> bool {
    matches!(
        action,
        g::ZERO
            | g::KEEP
            | g::REPLACE
            | g::INCR
            | g::DECR
            | g::INVERT
            | g::INCR_WRAP
            | g::DECR_WRAP
    )
}

fn set_capability(ctx: &mut GlContext, cap: u32, on: bool) -> bool {
    let st = &mut ctx.state;
    match cap {
        g::BLEND => st.blend = on,
        g::CULL_FACE => st.cull_face = on,
        g::DEPTH_TEST => st.depth_test = on,
        g::SCISSOR_TEST => st.scissor_test = on,
        g::STENCIL_TEST => st.stencil_test = on,
        g::DITHER => st.dither = on,
        g::POLYGON_OFFSET_FILL => st.polygon_offset_fill = on,
        g::SAMPLE_ALPHA_TO_COVERAGE => st.sample_alpha_to_coverage = on,
        g::SAMPLE_COVERAGE => st.sample_coverage = on,
        g::RASTERIZER_DISCARD if ctx.webgl2 => st.rasterizer_discard = on,
        _ => return false,
    }
    true
}

fn set_tex_param(t: &mut Texture, pname: u32, value: f64, webgl2: bool) -> bool {
    let v = value as u32;
    let wrap_ok = matches!(v, e::REPEAT | e::CLAMP_TO_EDGE | e::MIRRORED_REPEAT);
    match pname {
        g::TEXTURE_MIN_FILTER
            if matches!(v, e::NEAREST | e::LINEAR) || Texture::is_mipmap_filter(v) =>
        {
            t.min_filter = v
        }
        g::TEXTURE_MAG_FILTER if matches!(v, e::NEAREST | e::LINEAR) => t.mag_filter = v,
        g::TEXTURE_WRAP_S if wrap_ok => t.wrap[0] = v,
        g::TEXTURE_WRAP_T if wrap_ok => t.wrap[1] = v,
        g::TEXTURE_WRAP_R if webgl2 && wrap_ok => t.wrap[2] = v,
        g::TEXTURE_MIN_LOD if webgl2 => t.min_lod = value as f32,
        g::TEXTURE_MAX_LOD if webgl2 => t.max_lod = value as f32,
        g::TEXTURE_BASE_LEVEL if webgl2 => t.base_level = v,
        g::TEXTURE_MAX_LEVEL if webgl2 => t.max_level = v,
        g::TEXTURE_COMPARE_MODE if webgl2 => t.compare_mode = v,
        g::TEXTURE_COMPARE_FUNC if webgl2 => t.compare_func = v,
        g::TEXTURE_MAX_ANISOTROPY_EXT => t.max_anisotropy = (value as f32).max(1.0),
        _ => return false,
    }
    true
}

fn copy_sampler_into(so: &SamplerObject, t: &mut Texture) {
    t.min_filter = so.min_filter;
    t.mag_filter = so.mag_filter;
    t.wrap = so.wrap;
    t.min_lod = so.min_lod;
    t.max_lod = so.max_lod;
    t.compare_mode = so.compare_mode;
    t.compare_func = so.compare_func;
    t.max_anisotropy = so.max_anisotropy;
}

fn copy_texture_into(t: &Texture, so: &mut SamplerObject) {
    so.min_filter = t.min_filter;
    so.mag_filter = t.mag_filter;
    so.wrap = t.wrap;
    so.min_lod = t.min_lod;
    so.max_lod = t.max_lod;
    so.compare_mode = t.compare_mode;
    so.compare_func = t.compare_func;
    so.max_anisotropy = t.max_anisotropy;
}

fn bind_buffer(ctx: &mut GlContext, target: u32, id: u32) {
    if id != 0 {
        let element = target == g::ELEMENT_ARRAY_BUFFER;
        match ctx.buffers.get_mut(&id) {
            Some(b) => {
                let k = if element { 1 } else { 2 };
                if b.kind != 0 && b.kind != k {
                    ctx.set_error(g::INVALID_OPERATION);
                    return;
                }
                if ctx.bound_buffer(target).is_some()
                    && let Some(b) = ctx.buffers.get_mut(&id)
                {
                    b.kind = k;
                }
            }
            None => return,
        }
    }
    let st = &mut ctx.state;
    match target {
        g::ARRAY_BUFFER => st.array_buffer = id,
        g::ELEMENT_ARRAY_BUFFER => ctx.vao_mut().element_buffer = id,
        g::COPY_READ_BUFFER if ctx.webgl2 => st.copy_read_buffer = id,
        g::COPY_WRITE_BUFFER if ctx.webgl2 => st.copy_write_buffer = id,
        g::PIXEL_PACK_BUFFER if ctx.webgl2 => st.pixel_pack_buffer = id,
        g::PIXEL_UNPACK_BUFFER if ctx.webgl2 => st.pixel_unpack_buffer = id,
        g::UNIFORM_BUFFER if ctx.webgl2 => st.uniform_buffer = id,
        g::TRANSFORM_FEEDBACK_BUFFER if ctx.webgl2 => st.transform_feedback_buffer = id,
        _ => ctx.set_error(g::INVALID_ENUM),
    }
}

fn delete_object(ctx: &mut GlContext, k: u32, id: u32) {
    if id == 0 {
        return;
    }
    match k {
        kind::BUFFER => {
            ctx.buffers.remove(&id);
            let st = &mut ctx.state;
            for slot in [
                &mut st.array_buffer,
                &mut st.copy_read_buffer,
                &mut st.copy_write_buffer,
                &mut st.pixel_pack_buffer,
                &mut st.pixel_unpack_buffer,
                &mut st.uniform_buffer,
                &mut st.transform_feedback_buffer,
            ] {
                if *slot == id {
                    *slot = 0;
                }
            }
            for b in &mut st.uniform_bindings {
                if b.buffer == id {
                    *b = IndexedBinding::default();
                }
            }
            let vao = ctx.vao_mut();
            if vao.element_buffer == id {
                vao.element_buffer = 0;
            }
            for p in vao.pointers.iter_mut().flatten() {
                if p.buffer == id {
                    p.buffer = 0;
                }
            }
        }
        kind::TEXTURE => {
            ctx.textures.remove(&id);
            for unit in &mut ctx.state.texture_bindings {
                for slot in unit {
                    if *slot == id {
                        *slot = 0;
                    }
                }
            }
            detach_everywhere(
                ctx,
                |a| matches!(a, Attachment::Texture { id: t, .. } if t == id),
            );
        }
        kind::SHADER => {
            ctx.shaders.remove(&id);
        }
        kind::PROGRAM => {
            // The current program stays usable until replaced (GL keeps it).
            if ctx.state.program != id {
                ctx.programs.remove(&id);
            }
        }
        kind::FRAMEBUFFER => {
            ctx.framebuffers.remove(&id);
            if ctx.state.draw_framebuffer == id {
                ctx.state.draw_framebuffer = 0;
            }
            if ctx.state.read_framebuffer == id {
                ctx.state.read_framebuffer = 0;
            }
        }
        kind::RENDERBUFFER => {
            ctx.renderbuffers.remove(&id);
            if ctx.state.renderbuffer == id {
                ctx.state.renderbuffer = 0;
            }
            detach_everywhere(ctx, |a| a == Attachment::Renderbuffer(id));
        }
        kind::VERTEX_ARRAY => {
            ctx.vaos.remove(&id);
            if ctx.state.vao == id {
                ctx.state.vao = 0;
            }
        }
        kind::SAMPLER => {
            ctx.samplers.remove(&id);
            for slot in &mut ctx.state.sampler_bindings {
                if *slot == id {
                    *slot = 0;
                }
            }
        }
        kind::QUERY => {
            ctx.queries.remove(&id);
            ctx.active_queries.retain(|_, q| *q != id);
        }
        kind::TRANSFORM_FEEDBACK => {
            ctx.transform_feedbacks.remove(&id);
            if ctx.state.transform_feedback == id {
                ctx.state.transform_feedback = 0;
            }
        }
        _ => {}
    }
}

/// Detach matching attachments from the bound framebuffers (GL only
/// detaches from bound ones).
fn detach_everywhere(ctx: &mut GlContext, matches: impl Fn(Attachment) -> bool) {
    for id in [ctx.state.draw_framebuffer, ctx.state.read_framebuffer] {
        if let Some(fb) = ctx.framebuffers.get_mut(&id) {
            for slot in fb.colors.iter_mut().chain([&mut fb.depth, &mut fb.stencil]) {
                if slot.is_some_and(&matches) {
                    *slot = None;
                }
            }
        }
    }
}

fn attach(ctx: &mut GlContext, target: u32, attachment: u32, att: Option<Attachment>) {
    let Some(fb_id) = ctx.framebuffer_binding(target) else {
        ctx.set_error(g::INVALID_ENUM);
        return;
    };
    let webgl2 = ctx.webgl2;
    let Some(fb) = ctx.framebuffers.get_mut(&fb_id) else {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    };
    match attachment {
        g::DEPTH_ATTACHMENT => fb.depth = att,
        g::STENCIL_ATTACHMENT => fb.stencil = att,
        g::DEPTH_STENCIL_ATTACHMENT => {
            fb.depth = att;
            fb.stencil = att;
        }
        a if (g::COLOR_ATTACHMENT0..g::COLOR_ATTACHMENT0 + DRAW_BUFFERS as u32).contains(&a)
            && (webgl2 || a == g::COLOR_ATTACHMENT0) =>
        {
            fb.colors[(a - g::COLOR_ATTACHMENT0) as usize] = att;
        }
        _ => ctx.set_error(g::INVALID_ENUM),
    }
}

fn tex_storage(
    ctx: &mut GlContext,
    target: u32,
    levels: u32,
    internal: u32,
    w: u32,
    h: u32,
    d: u32,
) {
    let compressed = compressed_format(ctx, internal);
    let known = tex::info(internal).filter(|_| is_sized(internal));
    let Some(fmt) = known.or(compressed) else {
        ctx.set_error(g::INVALID_ENUM);
        return;
    };
    let is_3d = target == g::TEXTURE_3D;
    let depth = match target {
        g::TEXTURE_2D => 1,
        g::TEXTURE_CUBE_MAP => 6,
        g::TEXTURE_3D | g::TEXTURE_2D_ARRAY => d,
        _ => {
            ctx.set_error(g::INVALID_ENUM);
            return;
        }
    };
    let max_dim = if is_3d { w.max(h).max(d) } else { w.max(h) };
    let layers = if target == g::TEXTURE_CUBE_MAP {
        1
    } else {
        depth
    };
    if levels == 0
        || w == 0
        || h == 0
        || depth == 0
        || levels > 32 - max_dim.leading_zeros()
        || !fits_level(target, 0, [w, h, layers])
    {
        ctx.set_error(g::INVALID_VALUE);
        return;
    }
    if compressed.is_some()
        && (!w.is_multiple_of(bc::SIDE)
            || !h.is_multiple_of(bc::SIDE)
            || is_3d && !bc::EXTENSIONS[2].1.contains(&internal))
    {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    let id = ctx.bound_texture(target);
    let mut room = ctx.room();
    let place = Place::of(ctx, dim_of_target(target));
    let Some(t) = ctx
        .textures
        .get_mut(&id)
        .filter(|t| t.immutable_levels.is_none())
    else {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    };
    let half = |side: u32, level: u32| (side >> level).max(1);
    let sizes: Vec<[u32; 3]> = (0..levels)
        .map(|l| {
            let layers = if is_3d { half(depth, l) } else { depth };
            [half(w, l), half(h, l), layers]
        })
        .collect();
    let Some(images) = place.levels(&mut room, fmt, &sizes, 1) else {
        ctx.set_error(g::OUT_OF_MEMORY);
        return;
    };
    t.levels = images.into_iter().map(|i| Some(Arc::new(i))).collect();
    t.immutable_levels = Some(levels);
}

/// `copyTexImage2D` / `copyTexSubImage2D/3D`: `nums` = [sub, target, level,
/// internalformat, xoffset, yoffset, zoffset, x, y, width, height].
fn copy_tex_image(ctx: &mut GlContext, nums: &[f64]) {
    let n = |i: usize| nums.get(i).copied().unwrap_or(0.0);
    let (sub, target, level, internal) = (n(0) != 0.0, n(1) as u32, n(2) as u32, n(3) as u32);
    let (xo, yo, zo) = (n(4) as i32, n(5) as i32, n(6) as u32);
    let (x, y, w, h) = (n(7) as i32, n(8) as i32, n(9) as i32, n(10) as i32);
    if w < 0 || h < 0 || !sub && !fits_level(target, level, [w as u32, h as u32, 1]) {
        ctx.set_error(g::INVALID_VALUE);
        return;
    }
    let Some(src) = read_source(ctx) else {
        return;
    };
    if src.image.samples > 1 {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    let face = (g::TEXTURE_CUBE_MAP_POSITIVE_X..=g::TEXTURE_CUBE_MAP_NEGATIVE_Z)
        .contains(&target)
        .then(|| target - g::TEXTURE_CUBE_MAP_POSITIVE_X);
    let layer = face.unwrap_or(zo);
    let id = ctx.bound_texture(target);
    let mut room = ctx.room();
    let place = Place::of(ctx, dim_of_face(target));
    let Some(t) = ctx.textures.get_mut(&id) else {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    };
    if !sub {
        if t.immutable_levels.is_some() {
            ctx.set_error(g::INVALID_OPERATION);
            return;
        }
        let internal = if is_sized(internal) {
            internal
        } else {
            match internal {
                e::RGB => e::RGB,
                e::ALPHA | e::LUMINANCE | e::LUMINANCE_ALPHA => internal,
                _ => e::RGBA,
            }
        };
        let Some(fmt) = tex::info(internal) else {
            ctx.set_error(g::INVALID_ENUM);
            return;
        };
        let depth = if face.is_some() { 6 } else { 1 };
        let base = match (face, t.level(level)) {
            (Some(_), Some(img)) if img.w == w as u32 && img.h == h as u32 && img.format == fmt => {
                (**img).clone()
            }
            _ => match place.image(&mut room, fmt, [w as u32, h as u32, depth]) {
                Some(img) => img,
                None => {
                    ctx.set_error(g::OUT_OF_MEMORY);
                    return;
                }
            },
        };
        t.set_level(level, base);
        if t.target == 0 {
            t.target = if face.is_some() {
                g::TEXTURE_CUBE_MAP
            } else {
                target
            };
        }
    }
    let slot = t.levels.get_mut(level as usize).and_then(|l| l.as_mut());
    let Some(slot) = slot.filter(|i| bc::block_bytes(i.format.internal).is_none()) else {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    };
    let img = Arc::make_mut(slot);
    let (ox, oy) = if sub { (xo, yo) } else { (0, 0) };
    if ox < 0 || oy < 0 || ox + w > img.w as i32 || oy + h > img.h as i32 || layer >= img.d {
        ctx.set_error(g::INVALID_VALUE);
        return;
    }
    if img.card.is_some() {
        let source = [x, y, x.saturating_add(w), y.saturating_add(h)];
        let target = [ox, oy, ox + w, oy + h];
        let clip = [0, 0, img.w as i32, img.h as i32];
        let (from, to) = ((&*src.image, src.layer), (&*img, layer));
        card::copy(from, to, [source, target, clip], false, Keep::All);
        return;
    }
    for row in 0..h {
        for col in 0..w {
            let Some(c) = src.get(x + col, y + row) else {
                continue;
            };
            // Copy the stored (encoded) values for sRGB → sRGB copies.
            let c = if src.image.format.srgb && !img.format.srgb {
                c.map(|v| tex::srgb_lut()[(v * 255.0).round() as usize])
            } else if !src.image.format.srgb && img.format.srgb {
                [
                    tex::linear_to_srgb(c[0]),
                    tex::linear_to_srgb(c[1]),
                    tex::linear_to_srgb(c[2]),
                    c[3],
                ]
            } else {
                c
            };
            let i = (layer as usize * img.h as usize + (oy + row) as usize) * img.w as usize
                + (ox + col) as usize;
            let fmt = img.format;
            tex::store_into(
                &mut img.data,
                fmt,
                i * fmt.channels as usize,
                c,
                [true; 4],
                false,
            );
        }
    }
}

/// A taken render target image (put back after the draw).
pub(super) struct Taken {
    attachment: Option<Attachment>,
    pub image: Arc<Image>,
}

/// Mutable planes of the draw framebuffer for one operation.
pub(super) struct DrawTargets {
    /// Per draw buffer index: index into `taken` and the layer.
    pub colors: Vec<Option<(usize, u32)>>,
    pub depth: Option<(usize, u32)>,
    pub stencil: Option<(usize, u32)>,
    pub taken: Vec<Taken>,
    width: u32,
    height: u32,
    /// Texels per pixel.
    pub samples: u32,
    /// Default framebuffer (canvas pixel → internal scale applies).
    default: bool,
}

/// Take the draw framebuffer's images out of the context.
fn take_draw_targets(ctx: &mut GlContext) -> Option<DrawTargets> {
    let fb_id = ctx.state.draw_framebuffer;
    if fb_id == 0 {
        ctx.settle_frame();
        let color = ctx.samples.as_mut().unwrap_or(&mut ctx.color);
        let empty = Arc::new(Image::empty(e::RGBA8));
        let color = std::mem::replace(color, empty.clone());
        let depth = std::mem::replace(&mut ctx.depth_buf, empty);
        let (w, h, samples) = (color.w, color.h, color.samples);
        let draw = ctx.state.default_draw_buffer != g::NONE;
        return Some(DrawTargets {
            colors: vec![draw.then_some((0, 0))],
            depth: ctx.has_depth.then_some((1, 0)),
            stencil: ctx.has_stencil.then_some((1, 0)),
            taken: vec![
                Taken {
                    attachment: None,
                    image: color,
                },
                Taken {
                    attachment: None,
                    image: depth,
                },
            ],
            width: w,
            height: h,
            samples,
            default: true,
        });
    }
    if ctx.framebuffer_status(fb_id) != g::FRAMEBUFFER_COMPLETE {
        ctx.set_error(g::INVALID_FRAMEBUFFER_OPERATION);
        return None;
    }
    let fb = ctx.framebuffers.get(&fb_id)?;
    let colors_att: Vec<Option<Attachment>> = (0..DRAW_BUFFERS)
        .map(|i| {
            (fb.draw_buffers[i] == g::COLOR_ATTACHMENT0 + i as u32)
                .then_some(fb.colors[i])
                .flatten()
        })
        .collect();
    let (depth_att, stencil_att) = (fb.depth, fb.stencil);
    let (width, height) = ctx.framebuffer_size(fb_id);
    let mut taken: Vec<Taken> = Vec::new();
    let mut take = |ctx: &mut GlContext, a: Attachment| -> Option<(usize, u32)> {
        let layer = match a {
            Attachment::Texture { layer, .. } => layer,
            Attachment::Renderbuffer(_) => 0,
        };
        let same = |t: &Taken| match (t.attachment, a) {
            (
                Some(Attachment::Texture {
                    id: i1, level: l1, ..
                }),
                Attachment::Texture {
                    id: i2, level: l2, ..
                },
            ) => i1 == i2 && l1 == l2,
            (Some(x), y) => x == y,
            _ => false,
        };
        if let Some(i) = taken.iter().position(same) {
            return Some((i, layer));
        }
        let image = ctx.take_attachment(a)?;
        taken.push(Taken {
            attachment: Some(a),
            image,
        });
        Some((taken.len() - 1, layer))
    };
    let colors = colors_att
        .into_iter()
        .map(|a| a.and_then(|a| take(ctx, a)))
        .collect();
    let depth = depth_att.and_then(|a| take(ctx, a));
    let stencil = stencil_att.and_then(|a| take(ctx, a));
    Some(DrawTargets {
        colors,
        depth,
        stencil,
        samples: taken.first().map_or(1, |t| t.image.samples),
        taken,
        width,
        height,
        default: false,
    })
}

fn put_draw_targets(ctx: &mut GlContext, targets: DrawTargets) {
    let mut it = targets.taken.into_iter();
    if targets.default {
        if let Some(c) = it.next() {
            *ctx.samples.as_mut().unwrap_or(&mut ctx.color) = c.image;
        }
        if let Some(d) = it.next() {
            ctx.depth_buf = d.image;
        }
        ctx.drawn();
        return;
    }
    for t in it {
        if let Some(a) = t.attachment {
            ctx.put_attachment(a, t.image);
        }
    }
}

/// Mutable raster views of taken images.
fn raster_targets(dt: &mut DrawTargets) -> Targets<'_> {
    let (w, h, samples) = (dt.width, dt.height, dt.samples);
    let plane = w as usize * h as usize * samples as usize;
    // Each taken image is borrowed once: split the list into disjoint refs.
    let mut images: Vec<Option<&mut Image>> = dt
        .taken
        .iter_mut()
        .map(|t| Some(Arc::make_mut(&mut t.image)))
        .collect();
    let mut colors: Vec<Option<ColorTarget<'_>>> = Vec::new();
    let mut depth_plane: Option<&mut [f32]> = None;
    let mut stencil_plane: Option<&mut [u8]> = None;
    // Depth/stencil may share one image: take its planes first.
    let mut ds_index = None;
    if let Some((i, layer)) = dt.depth.or(dt.stencil) {
        ds_index = Some(i);
        if let Some(img) = images[i].take() {
            let at = layer as usize * plane;
            let Image {
                data,
                stencil,
                format,
                ..
            } = img;
            if dt.depth.is_some()
                && format.is_depth()
                && let Texels::F32(d) = data
            {
                depth_plane = d.get_mut(at..at + plane);
            }
            if dt.stencil.is_some() && !stencil.is_empty() {
                stencil_plane = stencil.get_mut(at..at + plane);
            }
        }
    }
    for c in &dt.colors {
        let target = c.and_then(|(i, layer)| {
            if Some(i) == ds_index {
                return None;
            }
            let img = images.get_mut(i)?.take()?;
            let format = img.format;
            let n = plane * format.channels as usize;
            let at = layer as usize * n;
            let data = match &mut img.data {
                Texels::U8(b) => TargetData::U8(b.get_mut(at..at + n)?),
                Texels::F32(f) => TargetData::F32(f.get_mut(at..at + n)?),
            };
            Some(ColorTarget { data, format })
        });
        colors.push(target);
    }
    Targets {
        colors,
        depth: depth_plane,
        stencil: stencil_plane,
        width: w,
        height: h,
        samples,
    }
}

/// Whether the bound uniform buffers are large enough; `copy` them into the
/// program's uniform values. (The card reads the buffers.)
fn load_uniform_blocks(ctx: &mut GlContext, program_id: u32, copy: bool) -> bool {
    let GlContext {
        programs,
        buffers,
        state,
        ..
    } = ctx;
    let Some(p) = programs.get_mut(&program_id) else {
        return true;
    };
    for b in &p.blocks {
        let binding = state.uniform_bindings[b.binding as usize];
        let Some(buffer) = buffers.get(&binding.buffer) else {
            return false;
        };
        let start = binding.offset as usize;
        let avail = if binding.size > 0 {
            (binding.size as usize).min(buffer.data.len().saturating_sub(start))
        } else {
            buffer.data.len().saturating_sub(start)
        };
        if avail < b.size as usize {
            return false;
        }
        if !copy {
            continue;
        }
        let data = &buffer.data[start..start + avail];
        for leaf in &b.leaves {
            for k in 0..leaf.comps as usize {
                let at = leaf.byte as usize + k * 4;
                let Some(raw) = data.get(at..at + 4) else {
                    continue;
                };
                let bits = [raw[0], raw[1], raw[2], raw[3]];
                let v = match leaf.scalar {
                    Base::Bool => f32::from(u8::from(u32::from_le_bytes(bits) != 0)),
                    _ => f32::from_le_bytes(bits),
                };
                if let Some(slot) = p.uniform_values.get_mut(leaf.slot as usize + k) {
                    *slot = v;
                }
            }
        }
    }
    true
}

/// Samplers the program's sampler uniforms reference, per unit × dim.
fn collect_samplers(ctx: &GlContext, program: &Program) -> Vec<Option<SamplerSpec>> {
    let mut specs: Vec<Option<SamplerSpec>> = (0..TEXTURE_UNITS * 4).map(|_| None).collect();
    for u in &program.uniforms {
        let Some(kind) = u.base.sampler() else {
            continue;
        };
        for i in 0..u.size {
            let unit = program
                .uniform_values
                .get((u.offset + i) as usize)
                .map_or(0, |v| v.to_bits() as usize);
            if unit >= TEXTURE_UNITS {
                continue;
            }
            let slot = unit * 4 + kind.dim.index();
            if specs[slot].is_none() {
                specs[slot] = ctx.sampler_for(unit, kind.dim);
            }
        }
    }
    specs
}

/// Validate and run one draw call.
pub(super) fn draw(ctx: &mut GlContext, call: DrawCall) {
    let program_id = ctx.state.program;
    if !ctx.programs.get(&program_id).is_some_and(|p| p.linked) {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    if call.elements.is_some() && ctx.vao().element_buffer == 0 {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    let copied = ctx.gpu.is_none();
    if !load_uniform_blocks(ctx, program_id, copied) {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    // Transform feedback capture spec.
    let tf_id = ctx.state.transform_feedback;
    let tf_active = ctx
        .transform_feedbacks
        .get(&tf_id)
        .is_some_and(|t| t.active && !t.paused);
    let needs_lanes = ctx.gpu.is_none() || tf_active;
    if needs_lanes && ctx.programs[&program_id].lanes().is_err() {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    if card::reads_target(ctx, &ctx.programs[&program_id]) {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    if tf_active && !feedback_fits(ctx, program_id, &call) {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    let tf_spec = tf_active.then(|| TfSpec {
        items: ctx.programs[&program_id].tf_items.clone(),
    });
    if ctx.gpu.is_some() {
        draw_on_card(ctx, program_id, &call, tf_spec);
        return;
    }
    let Some(mut dt) = take_draw_targets(ctx) else {
        return;
    };
    let specs = collect_samplers(ctx, &ctx.programs[&program_id]);
    let samplers: Vec<Option<Sampler<'_>>> = specs
        .iter()
        .map(|s| s.as_ref().map(SamplerSpec::view))
        .collect();
    let program = &ctx.programs[&program_id];
    let fs = program.fs.as_ref().expect("linked");
    let quads =
        fs.derivatives || (fs.implicit_lod && samplers.iter().flatten().any(|s| s.needs_lod()));
    let (scale_x, scale_y) = if dt.default {
        (ctx.sx, ctx.sy)
    } else {
        (1.0, 1.0)
    };
    let req = raster::DrawRequest {
        program,
        buffers: &ctx.buffers,
        state: &ctx.state,
        vao: ctx.vao(),
        samplers: &samplers,
        scale_x,
        scale_y,
        restart: ctx.webgl2,
        quads,
        tf: tf_spec.as_ref(),
    };
    let result = {
        let mut targets = raster_targets(&mut dt);
        raster::draw(&req, &mut targets, &call)
    };
    drop(samplers);
    drop(specs);
    put_draw_targets(ctx, dt);
    if result.out_of_memory {
        ctx.set_error(g::OUT_OF_MEMORY);
        return;
    }
    for (target, id) in ctx.active_queries.clone() {
        if let Some(q) = ctx.queries.get_mut(&id) {
            match target {
                g::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN => {}
                _ => q.result += result.samples,
            }
        }
    }
    if tf_active && !result.captured.is_empty() {
        write_transform_feedback(ctx, program_id, &result);
    }
}

/// The rest of [`draw`] with the graphics card. What transform feedback
/// captures the software computes: the page may read it at once.
fn draw_on_card(ctx: &mut GlContext, program_id: u32, call: &DrawCall, tf: Option<TfSpec>) {
    let mut refused = None;
    if !ctx.state.rasterizer_discard {
        let Some(dt) = take_draw_targets(ctx) else {
            return;
        };
        refused = card::draw(ctx, &dt, program_id, call).err();
        put_draw_targets(ctx, dt);
    }
    let program = &ctx.programs[&program_id];
    let reads = |stage: &Option<Arc<super::vm::Compiled>>| {
        stage.as_ref().is_some_and(|s| {
            let samples = |ty: &super::vm::Ty| ty.base.is_sampler();
            s.uniforms.iter().any(|u| samples(&u.ty))
        })
    };
    if tf.is_some() && reads(&program.vs) {
        refused.get_or_insert_with(|| "transform feedback of textures".to_owned());
    }
    if let Some(why) = refused {
        card::leave(ctx, &why);
        draw(ctx, call.clone());
        return;
    }
    let Some(tf) = tf else {
        return;
    };
    let mut state = ctx.state.clone();
    state.rasterizer_discard = true;
    if !load_uniform_blocks(ctx, program_id, true) {
        return;
    }
    let mut nothing = Targets {
        colors: Vec::new(),
        depth: None,
        stencil: None,
        width: 0,
        height: 0,
        samples: 1,
    };
    let result = raster::draw(
        &raster::DrawRequest {
            program: &ctx.programs[&program_id],
            buffers: &ctx.buffers,
            state: &state,
            vao: ctx.vao(),
            samplers: &[],
            scale_x: 1.0,
            scale_y: 1.0,
            restart: ctx.webgl2,
            quads: false,
            tf: Some(&tf),
        },
        &mut nothing,
        call,
    );
    if result.out_of_memory {
        ctx.set_error(g::OUT_OF_MEMORY);
    } else if !result.captured.is_empty() {
        write_transform_feedback(ctx, program_id, &result);
    }
}

/// Bytes a vertex takes in each transform feedback buffer.
fn feedback_strides(p: &Program) -> Vec<usize> {
    let sizes = p.tf_items.iter().map(|i| 4 * i.slots() as usize);
    if p.tf_mode == g::SEPARATE_ATTRIBS {
        sizes.collect()
    } else {
        vec![sizes.sum()]
    }
}

/// Whether `call` may run while transform feedback captures: a
/// non-indexed draw of the announced primitives whose results fit into the
/// bound buffers.
fn feedback_fits(ctx: &GlContext, program_id: u32, call: &DrawCall) -> bool {
    let tf = &ctx.transform_feedbacks[&ctx.state.transform_feedback];
    if call.elements.is_some() || call.mode != tf.primitive_mode {
        return false;
    }
    let count = call.count.max(0) as u64;
    let vertices = u64::from(call.instances)
        * match call.mode {
            g::TRIANGLES => count / 3 * 3,
            g::LINES => count / 2 * 2,
            _ => count,
        };
    feedback_strides(&ctx.programs[&program_id])
        .iter()
        .enumerate()
        .all(|(i, stride)| {
            let binding = &tf.bindings[i];
            let end = ctx
                .buffers
                .get(&binding.buffer)
                .map_or(0, |b| b.data.len() as u64);
            let mut room = end.saturating_sub(binding.offset);
            if binding.size > 0 {
                room = room.min(binding.size);
            }
            tf.written[i] + vertices * *stride as u64 <= room
        })
}

fn write_transform_feedback(ctx: &mut GlContext, program_id: u32, result: &raster::DrawResult) {
    let strides = feedback_strides(&ctx.programs[&program_id]);
    let per_vertex = strides.iter().sum::<usize>() / 4;
    let tf_id = ctx.state.transform_feedback;
    let GlContext {
        transform_feedbacks,
        buffers,
        active_queries,
        queries,
        ..
    } = ctx;
    let Some(tf) = transform_feedbacks.get_mut(&tf_id) else {
        return;
    };
    let mut from = 0;
    for (i, stride) in strides.iter().enumerate() {
        let binding = &tf.bindings[i];
        let Some(buffer) = buffers.get_mut(&binding.buffer) else {
            continue;
        };
        let at = binding.offset as usize + tf.written[i] as usize;
        let rows = result.captured.chunks_exact(per_vertex);
        for (out, row) in buffer.data[at..].chunks_exact_mut(*stride).zip(rows) {
            for (out, v) in out.chunks_exact_mut(4).zip(&row[from..]) {
                out.copy_from_slice(&v.to_le_bytes());
            }
        }
        buffer.touch(at..at + result.captured.len() / per_vertex * stride);
        tf.written[i] += (result.captured.len() / per_vertex * stride) as u64;
        from += stride / 4;
    }
    let per_primitive = match tf.primitive_mode {
        g::TRIANGLES => 3,
        g::LINES => 2,
        _ => 1,
    };
    if let Some(id) = active_queries.get(&g::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN)
        && let Some(q) = queries.get_mut(id)
    {
        q.result += (result.captured.len() / per_vertex / per_primitive) as u64;
    }
}

/// Region of a clear in target pixels: scissor (canvas pixels → internal)
/// ∩ target.
pub(super) fn clear_region(ctx: &GlContext, dt: &DrawTargets) -> (u32, u32, u32, u32) {
    let (w, h) = (dt.width as i32, dt.height as i32);
    if !ctx.state.scissor_test {
        return (0, 0, w as u32, h as u32);
    }
    let (sx, sy) = if dt.default {
        (ctx.sx, ctx.sy)
    } else {
        (1.0, 1.0)
    };
    let s = ctx.state.scissor;
    let x0 = ((s[0] as f32 * sx).floor() as i32).clamp(0, w);
    let y0 = ((s[1] as f32 * sy).floor() as i32).clamp(0, h);
    let x1 = (((s[0] + s[2]) as f32 * sx).ceil() as i32).clamp(x0, w);
    let y1 = (((s[1] + s[3]) as f32 * sy).ceil() as i32).clamp(y0, h);
    (x0 as u32, y0 as u32, x1 as u32, y1 as u32)
}

fn store_target(
    data: &mut TargetData<'_>,
    fmt: tex::Format,
    at: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    match data {
        TargetData::U8(b) => tex::store_bytes(b, fmt, at, rgba, mask, fmt.srgb),
        TargetData::F32(f) => tex::store_floats(f, fmt, at, rgba, mask),
    }
}

/// Set the components `mask` of every texel of `row` to those of `texel`.
fn fill_row<T: Copy>(row: &mut [T], texel: &[T], mask: [bool; 4]) {
    for out in row.chunks_exact_mut(texel.len()) {
        if mask == [true; 4] {
            out.copy_from_slice(texel);
            continue;
        }
        for ((out, v), on) in out.iter_mut().zip(texel).zip(mask) {
            if on {
                *out = *v;
            }
        }
    }
}

/// Fill a region of the given planes (colour per draw buffer, depth,
/// stencil).
fn fill_targets(
    ctx: &GlContext,
    dt: &mut DrawTargets,
    colors: &[Option<[f32; 4]>],
    depth: Option<f32>,
    stencil: Option<u8>,
) {
    if ctx.gpu.is_some() {
        card::fill(ctx, dt, colors, depth, stencil);
        return;
    }
    let (x0, y0, x1, y1) = clear_region(ctx, dt);
    let (x0, x1) = (x0 * dt.samples, x1 * dt.samples);
    let width = dt.width as usize * dt.samples as usize;
    let mask = ctx.state.color_mask;
    let stencil_mask = ctx.state.stencil[0].write_mask as u8;
    let mut targets = raster_targets(dt);
    for (i, target) in targets.colors.iter_mut().enumerate() {
        let (Some(t), Some(Some(color))) = (target, colors.get(i)) else {
            continue;
        };
        let c = t.format.channels as usize;
        let fmt = t.format;
        let row = |y: u32| {
            let row = y as usize * width;
            (row + x0 as usize) * c..(row + x1 as usize) * c
        };
        match &mut t.data {
            TargetData::U8(d) => {
                let mut texel = [0; 4];
                tex::store_bytes(&mut texel, fmt, 0, *color, [true; 4], fmt.srgb);
                (y0..y1).for_each(|y| fill_row(&mut d[row(y)], &texel[..c], mask));
            }
            TargetData::F32(d) => {
                let mut texel = [0.0; 4];
                tex::store_floats(&mut texel, fmt, 0, *color, [true; 4]);
                (y0..y1).for_each(|y| fill_row(&mut d[row(y)], &texel[..c], mask));
            }
        }
    }
    if let (Some(d), Some(value)) = (targets.depth.as_deref_mut(), depth) {
        for y in y0..y1 {
            let row = y as usize * width;
            d[row + x0 as usize..row + x1 as usize].fill(value);
        }
    }
    if let (Some(s), Some(value)) = (targets.stencil.as_deref_mut(), stencil) {
        for y in y0..y1 {
            let row = y as usize * width;
            for v in &mut s[row + x0 as usize..row + x1 as usize] {
                *v = (*v & !stencil_mask) | (value & stencil_mask);
            }
        }
    }
}

fn clear(ctx: &mut GlContext, mask: u32) {
    if mask & !(g::COLOR_BUFFER_BIT | g::DEPTH_BUFFER_BIT | g::STENCIL_BUFFER_BIT) != 0 {
        ctx.set_error(g::INVALID_VALUE);
        return;
    }
    let Some(mut dt) = take_draw_targets(ctx) else {
        return;
    };
    let mut color = ctx.state.clear_color;
    if dt.default && !ctx.alpha {
        color[3] = 1.0;
    }
    let colors: Vec<Option<[f32; 4]>> = if mask & g::COLOR_BUFFER_BIT != 0 {
        vec![Some(color); dt.colors.len()]
    } else {
        Vec::new()
    };
    let depth =
        (mask & g::DEPTH_BUFFER_BIT != 0 && ctx.state.depth_mask).then_some(ctx.state.clear_depth);
    let stencil = (mask & g::STENCIL_BUFFER_BIT != 0).then_some(ctx.state.clear_stencil as u8);
    fill_targets(ctx, &mut dt, &colors, depth, stencil);
    put_draw_targets(ctx, dt);
}

/// `clearBuffer{fv,iv,uiv,fi}`: `kind` 0 float, 1 int, 2 uint, 3 depth-stencil.
fn clear_buffer(ctx: &mut GlContext, buffer: u32, drawbuffer: i32, kind: u32, v: [f64; 4]) {
    let Some(mut dt) = take_draw_targets(ctx) else {
        return;
    };
    match buffer {
        g::COLOR => {
            let i = drawbuffer.max(0) as usize;
            if drawbuffer < 0 || i >= DRAW_BUFFERS {
                ctx.set_error(g::INVALID_VALUE);
            } else {
                let mut colors = vec![None; dt.colors.len().max(i + 1)];
                colors[i] = Some(match kind {
                    1 | 2 => v.map(int_slot),
                    _ => v.map(|x| x as f32),
                });
                fill_targets(ctx, &mut dt, &colors, None, None);
            }
        }
        g::DEPTH if kind == 0 => {
            if ctx.state.depth_mask {
                fill_targets(ctx, &mut dt, &[], Some((v[0] as f32).clamp(0.0, 1.0)), None);
            }
        }
        g::STENCIL if kind == 1 => fill_targets(ctx, &mut dt, &[], None, Some(v[0] as i32 as u8)),
        g::DEPTH_STENCIL if kind == 3 => {
            let depth = ctx
                .state
                .depth_mask
                .then_some((v[0] as f32).clamp(0.0, 1.0));
            fill_targets(ctx, &mut dt, &[], depth, Some(v[1] as i32 as u8));
        }
        _ => ctx.set_error(g::INVALID_ENUM),
    }
    put_draw_targets(ctx, dt);
}

/// Copy texels of `source` that lie `by` away into the part of `dst` within
/// `region` (both x0, y0, x1, y1) of a target of the same format.
fn copy_rows(
    source: &ReadSource,
    target: &mut TargetData<'_>,
    width: usize,
    region: [u32; 4],
    dst: [i64; 4],
    by: [i64; 2],
) {
    let img = &source.image;
    let c = img.format.channels as usize;
    let region = region.map(i64::from);
    let x0 = dst[0].max(region[0]).max(-by[0]);
    let y0 = dst[1].max(region[1]).max(-by[1]);
    let x1 = dst[2].min(region[2]).min(i64::from(img.w) - by[0]);
    let y1 = dst[3].min(region[3]).min(i64::from(img.h) - by[1]);
    if x0 >= x1 {
        return;
    }
    let n = (x1 - x0) as usize * c;
    for y in y0..y1 {
        let to = (y as usize * width + x0 as usize) * c;
        let row = source.layer as usize * img.h as usize + (y + by[1]) as usize;
        let from = (row * img.w as usize + (x0 + by[0]) as usize) * c;
        match (&mut *target, &img.data) {
            (TargetData::U8(t), Texels::U8(s)) => t[to..to + n].copy_from_slice(&s[from..from + n]),
            (TargetData::F32(t), Texels::F32(s)) => {
                t[to..to + n].copy_from_slice(&s[from..from + n]);
            }
            _ => {}
        }
    }
}

/// `blitFramebuffer` (colour from the read buffer to every draw buffer;
/// depth/stencil nearest only).
fn blit(ctx: &mut GlContext, src: [i32; 4], dst: [i32; 4], mask: u32, filter: u32) {
    if filter == e::LINEAR && mask & (g::DEPTH_BUFFER_BIT | g::STENCIL_BUFFER_BIT) != 0 {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    let read_fb = ctx.state.read_framebuffer;
    if ctx.framebuffer_samples(ctx.state.draw_framebuffer) > 0 {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    // Samples only resolve pixel by pixel.
    let resolves = ctx.framebuffer_samples(read_fb) > 0;
    if resolves && src != dst {
        ctx.set_error(g::INVALID_OPERATION);
        return;
    }
    let color_src = if mask & g::COLOR_BUFFER_BIT != 0 {
        let Some(mut source) = read_source(ctx) else {
            return;
        };
        source.image = if ctx.gpu.is_some() {
            card::resolved(ctx, source.image)
        } else {
            Image::resolved(source.image)
        };
        Some(source)
    } else {
        None
    };
    if resolves && let Some(source) = &color_src {
        // ... into the same format.
        let sizes = |f: tex::Format| (f.bits, f.kind, f.srgb);
        let same = |a| {
            ctx.attachment_format(a)
                .is_none_or(|f| sizes(f) == sizes(source.image.format))
        };
        let target = ctx.framebuffers.get(&ctx.state.draw_framebuffer);
        if !target.is_none_or(|fb| fb.colors.iter().flatten().all(|a| same(*a))) {
            ctx.set_error(g::INVALID_OPERATION);
            return;
        }
    }
    // Depth/stencil source image.
    let ds_src: Option<(Arc<Image>, u32)> =
        if mask & (g::DEPTH_BUFFER_BIT | g::STENCIL_BUFFER_BIT) != 0 {
            if read_fb == 0 {
                ctx.settle_frame();
                Some((ctx.depth_buf.clone(), 0))
            } else {
                ctx.framebuffers
                    .get(&read_fb)
                    .and_then(|fb| fb.depth.or(fb.stencil))
                    .and_then(|a| ctx.attachment_image(a))
            }
        } else {
            None
        }
        .map(|(image, layer)| match &image.card {
            Some(_) => (image, layer),
            None => (Image::resolved(image), layer),
        });
    let Some(mut dt) = take_draw_targets(ctx) else {
        return;
    };
    let (x0, y0, x1, y1) = clear_region(ctx, &dt);
    if ctx.gpu.is_some() {
        let rects = [src, dst, [x0, y0, x1, y1].map(|v| v as i32)];
        for (i, at) in dt.colors.iter().flatten() {
            if let Some(cs) = &color_src {
                let to = (&*dt.taken[*i].image, *at);
                card::copy(
                    (&cs.image, cs.layer),
                    to,
                    rects,
                    filter == e::LINEAR,
                    Keep::All,
                );
            }
        }
        let depths = mask & g::DEPTH_BUFFER_BIT != 0 && dt.depth.is_some();
        let stencils = mask & g::STENCIL_BUFFER_BIT != 0 && dt.stencil.is_some();
        if let (Some((image, layer)), Some((i, at))) = (&ds_src, dt.depth.or(dt.stencil))
            && (depths || stencils)
        {
            let to = (&*dt.taken[i].image, at);
            let keep = match (depths, stencils) {
                (true, true) => Keep::All,
                (true, false) => Keep::Depth,
                _ => Keep::Stencil,
            };
            card::copy((image, *layer), to, rects, false, keep);
        }
        put_draw_targets(ctx, dt);
        return;
    }
    let (dsx, dsy) = if dt.default {
        (ctx.sx, ctx.sy)
    } else {
        (1.0, 1.0)
    };
    let width = dt.width as usize;
    let mut targets = raster_targets(&mut dt);
    // Colours that only move are copied by rows.
    let mut color_src = color_src;
    let (from, to) = (src.map(i64::from), dst.map(i64::from));
    let moves = (dsx, dsy) == (1.0, 1.0)
        && to[2] - to[0] == from[2] - from[0]
        && to[3] - to[1] == from[3] - from[1]
        && to[0] < to[2]
        && to[1] < to[3];
    if moves
        && let Some(cs) = &color_src
        && cs.scale == (1.0, 1.0)
        && !cs.opaque
        && targets
            .colors
            .iter()
            .flatten()
            .all(|t| t.format == cs.image.format)
    {
        let by = [from[0] - to[0], from[1] - to[1]];
        for t in targets.colors.iter_mut().flatten() {
            copy_rows(cs, &mut t.data, width, [x0, y0, x1, y1], to, by);
        }
        color_src = None;
    }
    if color_src.is_none() && ds_src.is_none() {
        drop(targets);
        put_draw_targets(ctx, dt);
        return;
    }
    let (dx0, dy0, dx1, dy1) = (dst[0] as f32, dst[1] as f32, dst[2] as f32, dst[3] as f32);
    let (sx0, sy0, sx1, sy1) = (src[0] as f32, src[1] as f32, src[2] as f32, src[3] as f32);
    if dx1 == dx0 || dy1 == dy0 {
        drop(targets);
        put_draw_targets(ctx, dt);
        return;
    }
    let (lo_x, hi_x) = (dx0.min(dx1), dx0.max(dx1));
    let (lo_y, hi_y) = (dy0.min(dy1), dy0.max(dy1));
    let tx0 = ((lo_x * dsx).floor() as i32).max(x0 as i32);
    let tx1 = ((hi_x * dsx).ceil() as i32).min(x1 as i32);
    let ty0 = ((lo_y * dsy).floor() as i32).max(y0 as i32);
    let ty1 = ((hi_y * dsy).ceil() as i32).min(y1 as i32);
    for ty in ty0..ty1 {
        for tx in tx0..tx1 {
            // Framebuffer coordinate of the target pixel centre.
            let fx = (tx as f32 + 0.5) / dsx;
            let fy = (ty as f32 + 0.5) / dsy;
            let u = sx0 + (fx - dx0) * (sx1 - sx0) / (dx1 - dx0);
            let v = sy0 + (fy - dy0) * (sy1 - sy0) / (dy1 - dy0);
            let i = ty as usize * width + tx as usize;
            if let Some(cs) = &color_src {
                let c = if filter == e::LINEAR {
                    let (fu, fv) = (u - 0.5, v - 0.5);
                    let (iu, iv) = (fu.floor() as i32, fv.floor() as i32);
                    let (wu, wv) = (fu - fu.floor(), fv - fv.floor());
                    let tap = |x: i32, y: i32| {
                        cs.get(x, y).or_else(|| {
                            cs.get(
                                x.clamp(src[0].min(src[2]), src[0].max(src[2]) - 1),
                                y.clamp(src[1].min(src[3]), src[1].max(src[3]) - 1),
                            )
                        })
                    };
                    match (
                        tap(iu, iv),
                        tap(iu + 1, iv),
                        tap(iu, iv + 1),
                        tap(iu + 1, iv + 1),
                    ) {
                        (Some(a), Some(b), Some(c), Some(d)) => std::array::from_fn(|k| {
                            let top = a[k] + (b[k] - a[k]) * wu;
                            let bot = c[k] + (d[k] - c[k]) * wu;
                            top + (bot - top) * wv
                        }),
                        _ => continue,
                    }
                } else {
                    match cs.get(u.floor() as i32, v.floor() as i32) {
                        Some(c) => c,
                        None => continue,
                    }
                };
                // Linear value (sRGB sources decode); sRGB targets encode.
                let value = if cs.image.format.srgb {
                    let lut = tex::srgb_lut();
                    let dec = |v: f32| lut[(v * 255.0).round().clamp(0.0, 255.0) as usize];
                    [dec(c[0]), dec(c[1]), dec(c[2]), c[3]]
                } else {
                    c
                };
                for t in targets.colors.iter_mut().flatten() {
                    let fmt = t.format;
                    store_target(
                        &mut t.data,
                        fmt,
                        i * fmt.channels as usize,
                        value,
                        [true; 4],
                    );
                }
            }
            if let Some((img, layer)) = &ds_src {
                let (su, sv) = (u.floor() as i32, v.floor() as i32);
                if su >= 0 && sv >= 0 && (su as u32) < img.w && (sv as u32) < img.h {
                    let si = (*layer as usize * img.h as usize + sv as usize) * img.w as usize
                        + su as usize;
                    if mask & g::DEPTH_BUFFER_BIT != 0
                        && let (Some(d), Texels::F32(src_d)) =
                            (targets.depth.as_deref_mut(), &img.data)
                        && let Some(value) = src_d.get(si)
                    {
                        d[i] = *value;
                    }
                    if mask & g::STENCIL_BUFFER_BIT != 0
                        && let Some(s) = targets.stencil.as_deref_mut()
                        && let Some(value) = img.stencil.get(si)
                    {
                        s[i] = *value;
                    }
                }
            }
        }
    }
    drop(targets);
    put_draw_targets(ctx, dt);
}

fn framebuffer_attachment_parameter<'js>(
    js: &Ctx<'js>,
    ctx: &mut GlContext,
    target: u32,
    attachment: u32,
    pname: u32,
) -> Result<Value<'js>> {
    let Some(fb_id) = ctx.framebuffer_binding(target) else {
        ctx.set_error(g::INVALID_ENUM);
        return Ok(null(js));
    };
    let (att, format): (Option<Attachment>, Option<tex::Format>) = if fb_id == 0 {
        let f = match attachment {
            g::BACK_BUFFER => Some(ctx.color.format),
            g::DEPTH if ctx.has_depth => tex::info(e::DEPTH_COMPONENT24),
            g::STENCIL if ctx.has_stencil => tex::info(e::STENCIL_INDEX8),
            _ => None,
        };
        (None, f)
    } else {
        let Some(fb) = ctx.framebuffers.get(&fb_id) else {
            return Ok(null(js));
        };
        let a = match attachment {
            g::DEPTH_ATTACHMENT => fb.depth,
            g::STENCIL_ATTACHMENT => fb.stencil,
            g::DEPTH_STENCIL_ATTACHMENT => {
                if fb.depth != fb.stencil {
                    ctx.set_error(g::INVALID_OPERATION);
                    return Ok(null(js));
                }
                fb.depth
            }
            a if (g::COLOR_ATTACHMENT0..g::COLOR_ATTACHMENT0 + DRAW_BUFFERS as u32)
                .contains(&a) =>
            {
                fb.colors[(a - g::COLOR_ATTACHMENT0) as usize]
            }
            _ => {
                ctx.set_error(g::INVALID_ENUM);
                return Ok(null(js));
            }
        };
        (a, a.and_then(|a| ctx.attachment_format(a)))
    };
    let Some(fmt) = format else {
        return Ok(match pname {
            0x8CD0 => num(js, 0.0),
            _ => null(js),
        });
    };
    let bits = fmt.bits;
    let size = |k: usize| {
        let b = match attachment {
            g::DEPTH_ATTACHMENT | g::DEPTH => [0, 0, 0, 0, bits[4], 0],
            g::STENCIL_ATTACHMENT | g::STENCIL => [0, 0, 0, 0, 0, bits[5]],
            _ => bits,
        };
        f64::from(b[k])
    };
    Ok(match pname {
        0x8CD0 => num(
            js,
            match att {
                Some(Attachment::Texture { .. }) => 5890.0,
                Some(Attachment::Renderbuffer(_)) => 36161.0,
                // FRAMEBUFFER_DEFAULT.
                None => 33304.0,
            },
        ),
        0x8CD1 => match att {
            Some(Attachment::Texture { id, .. }) | Some(Attachment::Renderbuffer(id)) => {
                num(js, f64::from(id))
            }
            None => null(js),
        },
        0x8CD2 => match att {
            Some(Attachment::Texture { level, .. }) => num(js, f64::from(level)),
            _ => null(js),
        },
        0x8CD3 => match att {
            Some(Attachment::Texture { id, layer, .. })
                if ctx
                    .textures
                    .get(&id)
                    .is_some_and(|t| t.target == g::TEXTURE_CUBE_MAP) =>
            {
                num(js, f64::from(g::TEXTURE_CUBE_MAP_POSITIVE_X + layer))
            }
            Some(Attachment::Texture { .. }) => num(js, 0.0),
            _ => null(js),
        },
        0x8CD4 => match att {
            Some(Attachment::Texture { layer, .. }) => num(js, f64::from(layer)),
            _ => null(js),
        },
        0x8210 => num(
            js,
            if fmt.srgb {
                0x8C40 as f64
            } else {
                0x2601 as f64
            },
        ),
        0x8211 => num(
            js,
            match fmt.kind {
                tex::Kind::Int => 5124.0,
                tex::Kind::UInt => 5125.0,
                tex::Kind::Float => 5126.0,
                _ if matches!(fmt.internal, e::DEPTH_COMPONENT32F | e::DEPTH32F_STENCIL8) => 5126.0,
                tex::Kind::Snorm => 36764.0,
                _ => 35863.0,
            },
        ),
        0x8212 => num(js, size(0)),
        0x8213 => num(js, size(1)),
        0x8214 => num(js, size(2)),
        0x8215 => num(js, size(3)),
        0x8216 => num(js, size(4)),
        0x8217 => num(js, size(5)),
        _ => {
            ctx.set_error(g::INVALID_ENUM);
            null(js)
        }
    })
}

fn get_parameter<'js>(js: &Ctx<'js>, ctx: &mut GlContext, pname: u32) -> Result<Value<'js>> {
    let a = |values: &[f64]| -> Result<Value<'js>> { array(js, values) };
    let st = &ctx.state;
    let webgl2 = ctx.webgl2;
    let i4 = |v: [i32; 4]| {
        [
            f64::from(v[0]),
            f64::from(v[1]),
            f64::from(v[2]),
            f64::from(v[3]),
        ]
    };
    let f4 = |v: [f32; 4]| {
        [
            f64::from(v[0]),
            f64::from(v[1]),
            f64::from(v[2]),
            f64::from(v[3]),
        ]
    };
    let unit = st.texture_unit();
    let read_fb_format = || -> Option<tex::Format> {
        if st.read_framebuffer == 0 {
            return Some(ctx.color.format);
        }
        let fb = ctx.framebuffers.get(&st.read_framebuffer)?;
        let i = fb.read_buffer.checked_sub(g::COLOR_ATTACHMENT0)? as usize;
        ctx.attachment_format(fb.colors.get(i).copied().flatten()?)
    };
    let v: f64 = match pname {
        0x0D33 | 0x851C | 0x84E8 => f64::from(MAX_TEXTURE_SIZE),
        0x8869 => ATTRIB_SLOTS as f64,
        0x8872 | 0x8B4C => 16.0,
        0x8B4D => TEXTURE_UNITS as f64,
        0x8DFB => 4095.0,
        0x8DFD => 1024.0,
        0x8DFC => 30.0,
        0x0D50 => 4.0, // SUBPIXEL_BITS
        0x846D => return a(&[1.0, 1024.0]),
        0x846E => return a(&[1.0, 1.0]),
        0x0D3A => return a(&[32767.0, 32767.0]),
        0x1F02 => {
            return Ok(string(
                js,
                if webgl2 {
                    "WebGL 2.0 (OpenGL ES 3.0 Chromium)"
                } else {
                    "WebGL 1.0 (OpenGL ES 2.0 Chromium)"
                },
            ));
        }
        0x1F00 => return Ok(string(js, "WebKit")),
        0x1F01 => return Ok(string(js, "WebKit WebGL")),
        0x8B8C => {
            return Ok(string(
                js,
                if webgl2 {
                    "WebGL GLSL ES 3.00 (OpenGL ES GLSL ES 3.0 Chromium)"
                } else {
                    "WebGL GLSL ES 1.0 (OpenGL ES GLSL ES 1.0 Chromium)"
                },
            ));
        }
        0x9245 if ctx.extensions.contains("WEBGL_debug_renderer_info") => {
            return Ok(string(js, "Lumen"));
        }
        0x9246 if ctx.extensions.contains("WEBGL_debug_renderer_info") => {
            return Ok(string(js, "Lumen Software WebGL"));
        }
        0x0BA2 => return a(&i4(st.viewport)),
        0x0C10 => return a(&i4(st.scissor)),
        0x0C22 => return a(&f4(st.clear_color)),
        0x8005 => return a(&f4(st.blend_color)),
        0x0B70 => return a(&[f64::from(st.depth_range[0]), f64::from(st.depth_range[1])]),
        0x0B73 => f64::from(st.clear_depth),
        0x0B91 => f64::from(st.clear_stencil),
        0x0C23 => return a(&st.color_mask.map(|m| f64::from(u8::from(m)))),
        0x0B72 => return Ok(boolean(js, st.depth_mask)),
        0x0B74 => f64::from(st.depth_func),
        0x0B45 => f64::from(st.cull_mode),
        0x0B46 => f64::from(st.front_face),
        0x0B21 => f64::from(st.line_width),
        0x8038 => f64::from(st.polygon_offset[0]),
        0x2A00 => f64::from(st.polygon_offset[1]),
        0x80C9 => f64::from(st.blend_src_rgb),
        0x80C8 => f64::from(st.blend_dst_rgb),
        0x80CB => f64::from(st.blend_src_alpha),
        0x80CA => f64::from(st.blend_dst_alpha),
        0x8009 => f64::from(st.blend_eq_rgb),
        0x883D => f64::from(st.blend_eq_alpha),
        0x0B92 => f64::from(st.stencil[0].func),
        0x0B93 => f64::from(st.stencil[0].value_mask),
        0x0B97 => f64::from(st.stencil[0].reference),
        0x0B94 => f64::from(st.stencil[0].fail),
        0x0B95 => f64::from(st.stencil[0].zfail),
        0x0B96 => f64::from(st.stencil[0].zpass),
        0x0B98 => f64::from(st.stencil[0].write_mask),
        0x8800 => f64::from(st.stencil[1].func),
        0x8CA4 => f64::from(st.stencil[1].value_mask),
        0x8CA3 => f64::from(st.stencil[1].reference),
        0x8801 => f64::from(st.stencil[1].fail),
        0x8802 => f64::from(st.stencil[1].zfail),
        0x8803 => f64::from(st.stencil[1].zpass),
        0x8CA5 => f64::from(st.stencil[1].write_mask),
        0x80AA => f64::from(st.sample_coverage_value[0]),
        0x80AB => return Ok(boolean(js, st.sample_coverage_value[1] != 0.0)),
        0x8B8D => f64::from(st.program),
        0x8894 => f64::from(st.array_buffer),
        0x8895 => f64::from(ctx.vao().element_buffer),
        0x8069 => f64::from(st.texture_bindings[unit][0]),
        0x8514 => f64::from(st.texture_bindings[unit][2]),
        0x8CA6 => f64::from(st.draw_framebuffer),
        0x8CA7 => f64::from(st.renderbuffer),
        0x84E0 => f64::from(0x84C0 + st.active_texture),
        0x9240 => return Ok(boolean(js, st.unpack_flip_y)),
        0x9241 => return Ok(boolean(js, st.unpack_premultiply)),
        0x9243 => f64::from(st.unpack_colorspace),
        0x0CF5 => f64::from(st.unpack.alignment),
        0x0D05 => f64::from(st.pack.alignment),
        0x8192 => f64::from(st.generate_mipmap_hint),
        g::BLEND => return Ok(boolean(js, st.blend)),
        g::DEPTH_TEST => return Ok(boolean(js, st.depth_test)),
        g::CULL_FACE => return Ok(boolean(js, st.cull_face)),
        g::SCISSOR_TEST => return Ok(boolean(js, st.scissor_test)),
        g::STENCIL_TEST => return Ok(boolean(js, st.stencil_test)),
        g::DITHER => return Ok(boolean(js, st.dither)),
        g::POLYGON_OFFSET_FILL => return Ok(boolean(js, st.polygon_offset_fill)),
        g::SAMPLE_ALPHA_TO_COVERAGE => return Ok(boolean(js, st.sample_alpha_to_coverage)),
        g::SAMPLE_COVERAGE => return Ok(boolean(js, st.sample_coverage)),
        0x0D56 => {
            if ctx.has_depth && st.draw_framebuffer == 0 {
                24.0
            } else {
                0.0
            }
        }
        0x0D57 => {
            if ctx.has_stencil && st.draw_framebuffer == 0 {
                8.0
            } else {
                0.0
            }
        }
        0x0D52..=0x0D54 => 8.0,
        0x0D55 => {
            if ctx.alpha || st.draw_framebuffer != 0 {
                8.0
            } else {
                0.0
            }
        }
        0x80A8 => f64::from(ctx.framebuffer_samples(st.draw_framebuffer).min(1)),
        0x80A9 => f64::from(ctx.framebuffer_samples(st.draw_framebuffer)),
        0x86A3 => {
            let formats = bc::EXTENSIONS.iter().flat_map(|(_, formats)| *formats);
            let enabled = formats.filter(|f| compressed_format(ctx, **f).is_some());
            return a(&enabled.map(|f| f64::from(*f)).collect::<Vec<_>>());
        }
        0x8B9A => f64::from(read_fb_format().map_or(e::UNSIGNED_BYTE, |f| f.read_format().1)),
        0x8B9B => f64::from(read_fb_format().map_or(e::RGBA, |f| f.read_format().0)),
        // WebGL 2.
        0x8073 | 0x88FF if webgl2 => f64::from(MAX_LAYERS),
        0x8CDF | 0x8824 if webgl2 => 8.0,
        0x8D6B if webgl2 => 4_294_967_294.0,
        0x80E9 | 0x80E8 if webgl2 => 2_147_483_647.0,
        0x9125 | 0x8B4B | 0x9122 if webgl2 => 120.0,
        0x8A2D | 0x8A2B if webgl2 => 12.0,
        0x8B49 if webgl2 => 4096.0,
        0x8905 if webgl2 => 7.0,
        0x8904 if webgl2 => -8.0,
        0x8D57 if webgl2 => f64::from(MAX_SAMPLES),
        0x9111 if webgl2 => 0.0,
        0x84FD if webgl2 => 2.0,
        0x8A30 if webgl2 => 65536.0,
        0x8A2F if webgl2 => UNIFORM_BINDINGS as f64,
        0x8B4A if webgl2 => 16380.0,
        0x8A2E if webgl2 => 24.0,
        0x8A31 if webgl2 => 212_988.0,
        0x8A33 if webgl2 => 200_704.0,
        0x8C8A if webgl2 => 120.0,
        0x8C8B | 0x8C80 if webgl2 => 4.0,
        0x8A34 if webgl2 => 256.0,
        0x9247 if webgl2 => 0.0,
        0x85B5 if webgl2 || ctx.extensions.contains("OES_vertex_array_object") => f64::from(st.vao),
        0x8CAA if webgl2 => f64::from(st.read_framebuffer),
        0x8A28 if webgl2 => f64::from(st.uniform_buffer),
        0x8F36 if webgl2 => f64::from(st.copy_read_buffer),
        0x8F37 if webgl2 => f64::from(st.copy_write_buffer),
        0x88ED if webgl2 => f64::from(st.pixel_pack_buffer),
        0x88EF if webgl2 => f64::from(st.pixel_unpack_buffer),
        0x8C8F if webgl2 => f64::from(st.transform_feedback_buffer),
        0x8E25 if webgl2 => f64::from(st.transform_feedback),
        0x8919 if webgl2 => f64::from(st.sampler_bindings[unit]),
        0x806A if webgl2 => f64::from(st.texture_bindings[unit][1]),
        0x8C1D if webgl2 => f64::from(st.texture_bindings[unit][3]),
        0x0C02 if webgl2 => f64::from(if st.read_framebuffer == 0 {
            st.default_read_buffer
        } else {
            ctx.framebuffers
                .get(&st.read_framebuffer)
                .map_or(g::NONE, |f| f.read_buffer)
        }),
        0x8825..=0x882C if webgl2 => {
            let i = (pname - 0x8825) as usize;
            f64::from(if st.draw_framebuffer == 0 {
                if i == 0 {
                    st.default_draw_buffer
                } else {
                    g::NONE
                }
            } else {
                ctx.framebuffers
                    .get(&st.draw_framebuffer)
                    .map_or(g::NONE, |f| f.draw_buffers[i])
            })
        }
        g::RASTERIZER_DISCARD if webgl2 => return Ok(boolean(js, st.rasterizer_discard)),
        0x8E23 if webgl2 => {
            return Ok(boolean(
                js,
                ctx.transform_feedbacks
                    .get(&st.transform_feedback)
                    .is_some_and(|t| t.paused),
            ));
        }
        0x8E24 if webgl2 => {
            return Ok(boolean(
                js,
                ctx.transform_feedbacks
                    .get(&st.transform_feedback)
                    .is_some_and(|t| t.active),
            ));
        }
        0x0CF2 if webgl2 => f64::from(st.unpack.row_length),
        0x806E if webgl2 => f64::from(st.unpack.image_height),
        0x0CF4 if webgl2 => f64::from(st.unpack.skip_pixels),
        0x0CF3 if webgl2 => f64::from(st.unpack.skip_rows),
        0x806D if webgl2 => f64::from(st.unpack.skip_images),
        0x0D02 if webgl2 => f64::from(st.pack.row_length),
        0x0D04 if webgl2 => f64::from(st.pack.skip_pixels),
        0x0D03 if webgl2 => f64::from(st.pack.skip_rows),
        0x8B8B if webgl2 || ctx.extensions.contains("OES_standard_derivatives") => {
            f64::from(st.derivative_hint)
        }
        0x84FF if ctx.extensions.contains("EXT_texture_filter_anisotropic") => 16.0,
        _ => {
            ctx.set_error(g::INVALID_ENUM);
            return Ok(null(js));
        }
    };
    Ok(num(js, v))
}

/// A depth between 0 and 1 (NaN is 0).
fn unit(depth: f64) -> f32 {
    let depth = depth as f32;
    if depth > 0.0 { depth.min(1.0) } else { 0.0 }
}
