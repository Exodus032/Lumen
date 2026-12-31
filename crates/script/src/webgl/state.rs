//! WebGL 1/2 context and object state: buffers, textures and samplers,
//! vertex arrays, framebuffers/renderbuffers, programs (linking, uniform
//! tables, uniform blocks), queries and transform feedback objects.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use lumen_common::canvas::CanvasService;

use super::card::{self, CardBuffer, CardProgram, Gpu, Place};
use super::exec::LaneProgram;
use super::glsl;
use super::lower::{Input, Wiring};
use super::raster::TfItem;
use super::tabs::{Room, Share};
use super::tex::{self, Format, Image, Texels};
use super::vm::{Base, BlockLeaf, Compiled, Dim, Stage, Ty};

/// Things by their GL names, which this side gives out one after the other.
pub type IdMap<T> = HashMap<u32, T, BuildHasherDefault<IdHasher>>;

#[derive(Default)]
pub struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("names are numbers");
    }

    fn write_u32(&mut self, name: u32) {
        // (The table looks at the highest bits, and at the lowest.)
        let spread = u64::from(name).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = spread ^ spread >> 32;
    }
}

/// GL enum values the software implementation cares about.
#[allow(dead_code)]
pub mod g {
    pub const POINTS: u32 = 0;
    pub const LINES: u32 = 1;
    pub const LINE_LOOP: u32 = 2;
    pub const LINE_STRIP: u32 = 3;
    pub const TRIANGLES: u32 = 4;
    pub const TRIANGLE_STRIP: u32 = 5;
    pub const TRIANGLE_FAN: u32 = 6;

    pub const DEPTH_BUFFER_BIT: u32 = 0x100;
    pub const STENCIL_BUFFER_BIT: u32 = 0x400;
    pub const COLOR_BUFFER_BIT: u32 = 0x4000;

    pub const NEVER: u32 = 0x200;
    pub const LESS: u32 = 0x201;
    pub const EQUAL: u32 = 0x202;
    pub const LEQUAL: u32 = 0x203;
    pub const GREATER: u32 = 0x204;
    pub const NOTEQUAL: u32 = 0x205;
    pub const GEQUAL: u32 = 0x206;
    pub const ALWAYS: u32 = 0x207;

    pub const KEEP: u32 = 0x1E00;
    pub const REPLACE: u32 = 0x1E01;
    pub const INCR: u32 = 0x1E02;
    pub const DECR: u32 = 0x1E03;
    pub const INVERT: u32 = 0x150A;
    pub const INCR_WRAP: u32 = 0x8507;
    pub const DECR_WRAP: u32 = 0x8508;

    pub const ZERO: u32 = 0;
    pub const ONE: u32 = 1;
    pub const SRC_COLOR: u32 = 0x300;
    pub const ONE_MINUS_SRC_COLOR: u32 = 0x301;
    pub const SRC_ALPHA: u32 = 0x302;
    pub const ONE_MINUS_SRC_ALPHA: u32 = 0x303;
    pub const DST_ALPHA: u32 = 0x304;
    pub const ONE_MINUS_DST_ALPHA: u32 = 0x305;
    pub const DST_COLOR: u32 = 0x306;
    pub const ONE_MINUS_DST_COLOR: u32 = 0x307;
    pub const SRC_ALPHA_SATURATE: u32 = 0x308;
    pub const CONSTANT_COLOR: u32 = 0x8001;
    pub const ONE_MINUS_CONSTANT_COLOR: u32 = 0x8002;
    pub const CONSTANT_ALPHA: u32 = 0x8003;
    pub const ONE_MINUS_CONSTANT_ALPHA: u32 = 0x8004;

    pub const FUNC_ADD: u32 = 0x8006;
    pub const FUNC_SUBTRACT: u32 = 0x800A;
    pub const FUNC_REVERSE_SUBTRACT: u32 = 0x800B;
    pub const MIN: u32 = 0x8007;
    pub const MAX: u32 = 0x8008;

    pub const FRONT: u32 = 0x404;
    pub const BACK: u32 = 0x405;
    pub const FRONT_AND_BACK: u32 = 0x408;
    pub const CW: u32 = 0x900;
    pub const CCW: u32 = 0x901;
    pub const NONE: u32 = 0;

    pub const BLEND: u32 = 0xBE2;
    pub const CULL_FACE: u32 = 0xB44;
    pub const DEPTH_TEST: u32 = 0xB71;
    pub const SCISSOR_TEST: u32 = 0xC11;
    pub const STENCIL_TEST: u32 = 0xB90;
    pub const DITHER: u32 = 0xBD0;
    pub const POLYGON_OFFSET_FILL: u32 = 0x8037;
    pub const SAMPLE_ALPHA_TO_COVERAGE: u32 = 0x809E;
    pub const SAMPLE_COVERAGE: u32 = 0x80A0;
    pub const RASTERIZER_DISCARD: u32 = 0x8C89;

    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    pub const COPY_READ_BUFFER: u32 = 0x8F36;
    pub const COPY_WRITE_BUFFER: u32 = 0x8F37;
    pub const PIXEL_PACK_BUFFER: u32 = 0x88EB;
    pub const PIXEL_UNPACK_BUFFER: u32 = 0x88EC;
    pub const UNIFORM_BUFFER: u32 = 0x8A11;
    pub const TRANSFORM_FEEDBACK_BUFFER: u32 = 0x8C8E;
    pub const STATIC_DRAW: u32 = 0x88E4;

    pub const TEXTURE_2D: u32 = 0xDE1;
    pub const TEXTURE_3D: u32 = 0x806F;
    pub const TEXTURE_2D_ARRAY: u32 = 0x8C1A;
    pub const TEXTURE_CUBE_MAP: u32 = 0x8513;
    pub const TEXTURE_CUBE_MAP_POSITIVE_X: u32 = 0x8515;
    pub const TEXTURE_CUBE_MAP_NEGATIVE_Z: u32 = 0x851A;

    pub const TEXTURE_MAG_FILTER: u32 = 0x2800;
    pub const TEXTURE_MIN_FILTER: u32 = 0x2801;
    pub const TEXTURE_WRAP_S: u32 = 0x2802;
    pub const TEXTURE_WRAP_T: u32 = 0x2803;
    pub const TEXTURE_WRAP_R: u32 = 0x8072;
    pub const TEXTURE_MIN_LOD: u32 = 0x813A;
    pub const TEXTURE_MAX_LOD: u32 = 0x813B;
    pub const TEXTURE_BASE_LEVEL: u32 = 0x813C;
    pub const TEXTURE_MAX_LEVEL: u32 = 0x813D;
    pub const TEXTURE_COMPARE_MODE: u32 = 0x884C;
    pub const TEXTURE_COMPARE_FUNC: u32 = 0x884D;
    pub const TEXTURE_IMMUTABLE_FORMAT: u32 = 0x912F;
    pub const TEXTURE_IMMUTABLE_LEVELS: u32 = 0x82DF;
    pub const TEXTURE_MAX_ANISOTROPY_EXT: u32 = 0x84FE;
    pub const COMPARE_REF_TO_TEXTURE: u32 = 0x884E;

    pub const FRAMEBUFFER: u32 = 0x8D40;
    pub const READ_FRAMEBUFFER: u32 = 0x8CA8;
    pub const DRAW_FRAMEBUFFER: u32 = 0x8CA9;
    pub const RENDERBUFFER: u32 = 0x8D41;
    pub const COLOR_ATTACHMENT0: u32 = 0x8CE0;
    pub const DEPTH_ATTACHMENT: u32 = 0x8D00;
    pub const STENCIL_ATTACHMENT: u32 = 0x8D20;
    pub const DEPTH_STENCIL_ATTACHMENT: u32 = 0x821A;
    pub const BACK_BUFFER: u32 = 0x405;
    pub const COLOR: u32 = 0x1800;
    pub const DEPTH: u32 = 0x1801;
    pub const STENCIL: u32 = 0x1802;
    pub const DEPTH_STENCIL: u32 = 0x84F9;
    pub const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
    pub const FRAMEBUFFER_INCOMPLETE_ATTACHMENT: u32 = 0x8CD6;
    pub const FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT: u32 = 0x8CD7;
    pub const FRAMEBUFFER_INCOMPLETE_DIMENSIONS: u32 = 0x8CD9;
    pub const FRAMEBUFFER_UNSUPPORTED: u32 = 0x8CDD;
    pub const FRAMEBUFFER_INCOMPLETE_MULTISAMPLE: u32 = 0x8D56;

    pub const ANY_SAMPLES_PASSED: u32 = 0x8C2F;
    pub const ANY_SAMPLES_PASSED_CONSERVATIVE: u32 = 0x8D6A;
    pub const TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN: u32 = 0x8C88;
    pub const INTERLEAVED_ATTRIBS: u32 = 0x8C8C;
    pub const SEPARATE_ATTRIBS: u32 = 0x8C8D;

    pub const NO_ERROR: u32 = 0;
    pub const INVALID_ENUM: u32 = 0x0500;
    pub const INVALID_VALUE: u32 = 0x0501;
    pub const INVALID_OPERATION: u32 = 0x0502;
    pub const OUT_OF_MEMORY: u32 = 0x0505;
    pub const INVALID_FRAMEBUFFER_OPERATION: u32 = 0x0506;
}

pub const ATTRIB_SLOTS: usize = 16;
pub const TEXTURE_UNITS: usize = 32;
pub const DRAW_BUFFERS: usize = 8;
pub const MAX_VARYING_VECTORS: u32 = 30;
/// `MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS`.
pub const MAX_FEEDBACK_COMPONENTS: u32 = 120;
pub const UNIFORM_BINDINGS: usize = 24;
pub const TF_BINDINGS: usize = 4;
/// Internal rasterizer budget of the default framebuffer. Larger canvases
/// render at a reduced resolution and are upscaled when composited.
pub const MAX_INTERNAL_PIXELS: u64 = 160_000;

#[derive(Clone, Copy, Debug)]
pub struct AttribPointer {
    pub buffer: u32,
    pub size: u32,
    pub ty: u32,
    pub normalized: bool,
    /// `vertexAttribIPointer`: integer values, no conversion.
    pub integer: bool,
    pub stride: i32,
    pub offset: i64,
}

/// Vertex array object state (the default one is id 0).
#[derive(Clone, Debug, Default)]
pub struct VertexArray {
    pub element_buffer: u32,
    pub enabled: [bool; ATTRIB_SLOTS],
    pub pointers: [Option<AttribPointer>; ATTRIB_SLOTS],
    pub divisors: [u32; ATTRIB_SLOTS],
}

#[derive(Clone, Copy, Debug)]
pub struct StencilFace {
    pub func: u32,
    pub reference: i32,
    pub value_mask: u32,
    pub write_mask: u32,
    pub fail: u32,
    pub zfail: u32,
    pub zpass: u32,
}

impl Default for StencilFace {
    fn default() -> StencilFace {
        StencilFace {
            func: g::ALWAYS,
            reference: 0,
            value_mask: 0xFFFF_FFFF,
            write_mask: 0xFFFF_FFFF,
            fail: g::KEEP,
            zfail: g::KEEP,
            zpass: g::KEEP,
        }
    }
}

/// An indexed buffer binding (`bindBufferBase/Range`).
#[derive(Clone, Copy, Debug, Default)]
pub struct IndexedBinding {
    pub buffer: u32,
    pub offset: u64,
    /// 0: the whole buffer (`bindBufferBase`).
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct GlState {
    pub array_buffer: u32,
    pub vao: u32,
    pub active_texture: u32,
    /// Texture bound per unit and target (`Dim::index()`).
    pub texture_bindings: [[u32; 4]; TEXTURE_UNITS],
    pub sampler_bindings: [u32; TEXTURE_UNITS],
    pub program: u32,
    pub draw_framebuffer: u32,
    pub read_framebuffer: u32,
    pub renderbuffer: u32,
    pub copy_read_buffer: u32,
    pub copy_write_buffer: u32,
    pub pixel_pack_buffer: u32,
    pub pixel_unpack_buffer: u32,
    pub uniform_buffer: u32,
    pub transform_feedback_buffer: u32,
    pub uniform_bindings: [IndexedBinding; UNIFORM_BINDINGS],
    pub transform_feedback: u32,
    pub viewport: [i32; 4],
    pub scissor: [i32; 4],
    pub scissor_test: bool,
    pub blend: bool,
    pub blend_src_rgb: u32,
    pub blend_dst_rgb: u32,
    pub blend_src_alpha: u32,
    pub blend_dst_alpha: u32,
    pub blend_eq_rgb: u32,
    pub blend_eq_alpha: u32,
    pub blend_color: [f32; 4],
    pub depth_test: bool,
    pub depth_func: u32,
    pub depth_mask: bool,
    pub depth_range: [f32; 2],
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: i32,
    pub color_mask: [bool; 4],
    pub cull_face: bool,
    pub cull_mode: u32,
    pub front_face: u32,
    pub stencil_test: bool,
    /// Front and back stencil state.
    pub stencil: [StencilFace; 2],
    pub polygon_offset_fill: bool,
    pub polygon_offset: [f32; 2],
    pub rasterizer_discard: bool,
    pub dither: bool,
    pub sample_alpha_to_coverage: bool,
    pub sample_coverage: bool,
    pub sample_coverage_value: [f32; 2],
    pub attrib_values: [[f32; 4]; ATTRIB_SLOTS],
    /// Generic attribute value types (0 float, 1 int, 2 uint).
    pub attrib_value_types: [u8; ATTRIB_SLOTS],
    pub unpack: tex::Store,
    pub pack: tex::Store,
    pub unpack_flip_y: bool,
    pub unpack_premultiply: bool,
    pub unpack_colorspace: u32,
    pub line_width: f32,
    pub generate_mipmap_hint: u32,
    pub derivative_hint: u32,
    /// Draw buffer of the default framebuffer (BACK or NONE).
    pub default_draw_buffer: u32,
    pub default_read_buffer: u32,
}

impl GlState {
    pub fn new(viewport: [i32; 4]) -> GlState {
        GlState {
            array_buffer: 0,
            vao: 0,
            active_texture: 0,
            texture_bindings: [[0; 4]; TEXTURE_UNITS],
            sampler_bindings: [0; TEXTURE_UNITS],
            program: 0,
            draw_framebuffer: 0,
            read_framebuffer: 0,
            renderbuffer: 0,
            copy_read_buffer: 0,
            copy_write_buffer: 0,
            pixel_pack_buffer: 0,
            pixel_unpack_buffer: 0,
            uniform_buffer: 0,
            transform_feedback_buffer: 0,
            uniform_bindings: [IndexedBinding::default(); UNIFORM_BINDINGS],
            transform_feedback: 0,
            viewport,
            scissor: [0, 0, viewport[2], viewport[3]],
            scissor_test: false,
            blend: false,
            blend_src_rgb: g::ONE,
            blend_dst_rgb: g::ZERO,
            blend_src_alpha: g::ONE,
            blend_dst_alpha: g::ZERO,
            blend_eq_rgb: g::FUNC_ADD,
            blend_eq_alpha: g::FUNC_ADD,
            blend_color: [0.0; 4],
            depth_test: false,
            depth_func: g::LESS,
            depth_mask: true,
            depth_range: [0.0, 1.0],
            clear_color: [0.0; 4],
            clear_depth: 1.0,
            clear_stencil: 0,
            color_mask: [true; 4],
            cull_face: false,
            cull_mode: g::BACK,
            front_face: g::CCW,
            stencil_test: false,
            stencil: [StencilFace::default(); 2],
            polygon_offset_fill: false,
            polygon_offset: [0.0, 0.0],
            rasterizer_discard: false,
            dither: true,
            sample_alpha_to_coverage: false,
            sample_coverage: false,
            sample_coverage_value: [1.0, 0.0],
            attrib_values: [[0.0, 0.0, 0.0, 1.0]; ATTRIB_SLOTS],
            attrib_value_types: [0; ATTRIB_SLOTS],
            unpack: tex::Store::default(),
            pack: tex::Store::default(),
            unpack_flip_y: false,
            unpack_premultiply: false,
            unpack_colorspace: 0x9244,
            line_width: 1.0,
            generate_mipmap_hint: 0x1100,
            derivative_hint: 0x1100,
            default_draw_buffer: g::BACK,
            default_read_buffer: g::BACK,
        }
    }

    pub fn texture_unit(&self) -> usize {
        (self.active_texture as usize).min(TEXTURE_UNITS - 1)
    }
}

pub struct Buffer {
    pub data: Vec<u8>,
    pub usage: u32,
    /// Bound as ELEMENT_ARRAY_BUFFER (or other targets) at least once; WebGL
    /// forbids mixing the two.
    pub kind: u8,
    /// Another one after every change ([`Buffer::touch`]).
    pub version: u64,
    /// Its bytes on the graphics card, without the changes in `dirty`.
    pub card: Option<CardBuffer>,
    pub dirty: Option<Range<usize>>,
}

impl Buffer {
    pub fn new(data: Vec<u8>, usage: u32, kind: u8) -> Buffer {
        let mut buffer = Buffer {
            data,
            usage,
            kind,
            version: 0,
            card: None,
            dirty: None,
        };
        buffer.touch(0..0);
        buffer
    }

    /// The bytes `part` of [`Buffer::data`] changed.
    pub fn touch(&mut self, part: Range<usize>) {
        static VERSIONS: AtomicU64 = AtomicU64::new(1);
        self.version = VERSIONS.fetch_add(1, Ordering::Relaxed);
        if self.card.is_some() && !part.is_empty() {
            self.dirty = Some(match self.dirty.take() {
                Some(d) => d.start.min(part.start)..d.end.max(part.end),
                None => part,
            });
        }
    }
}

pub struct Texture {
    /// Target the texture was first bound to (0 before).
    pub target: u32,
    /// Mip levels; each holds all faces/layers/slices of that level.
    pub levels: Vec<Option<Arc<Image>>>,
    pub min_filter: u32,
    pub mag_filter: u32,
    pub wrap: [u32; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    pub base_level: u32,
    pub max_level: u32,
    pub compare_mode: u32,
    pub compare_func: u32,
    pub max_anisotropy: f32,
    /// `texStorage*`: immutable level count.
    pub immutable_levels: Option<u32>,
}

impl Texture {
    pub fn new() -> Texture {
        Texture {
            target: 0,
            levels: Vec::new(),
            min_filter: tex::e::NEAREST_MIPMAP_LINEAR,
            mag_filter: tex::e::LINEAR,
            wrap: [tex::e::REPEAT; 3],
            min_lod: -1000.0,
            max_lod: 1000.0,
            base_level: 0,
            max_level: 1000,
            compare_mode: g::NONE,
            compare_func: g::LEQUAL,
            max_anisotropy: 1.0,
            immutable_levels: None,
        }
    }

    pub fn dim(&self) -> Option<Dim> {
        dim_of_target(self.target)
    }

    pub fn level(&self, level: u32) -> Option<&Arc<Image>> {
        self.levels.get(level as usize).and_then(|l| l.as_ref())
    }

    pub fn set_level(&mut self, level: u32, image: Image) {
        let i = level as usize;
        if self.levels.len() <= i {
            self.levels.resize(i + 1, None);
        }
        self.levels[i] = Some(Arc::new(image));
    }

    pub fn is_mipmap_filter(filter: u32) -> bool {
        matches!(
            filter,
            tex::e::NEAREST_MIPMAP_NEAREST
                | tex::e::LINEAR_MIPMAP_NEAREST
                | tex::e::NEAREST_MIPMAP_LINEAR
                | tex::e::LINEAR_MIPMAP_LINEAR
        )
    }
}

/// Sampler object parameters (they override the texture's).
#[derive(Clone, Debug)]
pub struct SamplerObject {
    pub min_filter: u32,
    pub mag_filter: u32,
    pub wrap: [u32; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    pub compare_mode: u32,
    pub compare_func: u32,
    pub max_anisotropy: f32,
}

impl Default for SamplerObject {
    fn default() -> SamplerObject {
        SamplerObject {
            min_filter: tex::e::NEAREST_MIPMAP_LINEAR,
            mag_filter: tex::e::LINEAR,
            wrap: [tex::e::REPEAT; 3],
            min_lod: -1000.0,
            max_lod: 1000.0,
            compare_mode: g::NONE,
            compare_func: g::LEQUAL,
            max_anisotropy: 1.0,
        }
    }
}

pub fn dim_of_target(target: u32) -> Option<Dim> {
    match target {
        g::TEXTURE_2D => Some(Dim::D2),
        g::TEXTURE_3D => Some(Dim::D3),
        g::TEXTURE_CUBE_MAP => Some(Dim::Cube),
        g::TEXTURE_2D_ARRAY => Some(Dim::Array),
        _ => None,
    }
}

pub struct Shader {
    pub stage: Stage,
    pub source: String,
    pub compiled: Option<Arc<Compiled>>,
    pub log: String,
    pub compile_attempted: bool,
}

/// An active uniform (a leaf: arrays of basic types are one entry).
#[derive(Clone, Debug)]
pub struct UniformInfo {
    /// GL name (`a.b[0]` for arrays).
    pub name: String,
    pub base: Base,
    /// Array length (1 for non-arrays).
    pub size: u32,
    /// Program uniform slot of element 0.
    pub offset: u32,
    pub block: Option<u32>,
    pub block_offset: u32,
    pub array_stride: u32,
    pub matrix_stride: u32,
}

impl UniformInfo {
    pub fn slots(&self) -> u32 {
        self.base.slots() as u32 * self.size
    }
}

pub struct AttributeInfo {
    pub name: String,
    pub base: Base,
    pub size: u32,
    pub location: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct VaryingLink {
    pub vs_off: u32,
    pub fs_off: u32,
    pub slots: u32,
    pub flat: bool,
}

/// A uniform block of a linked program.
#[derive(Clone, Debug)]
pub struct ProgramBlock {
    pub name: String,
    pub size: u32,
    pub binding: u32,
    /// Indices into `Program::uniforms`.
    pub members: Vec<u32>,
    /// Buffer reads into program uniform slots.
    pub leaves: Vec<BlockLeaf>,
    pub vertex: bool,
    pub fragment: bool,
}

pub struct Program {
    pub vs_shader: u32,
    pub fs_shader: u32,
    pub linked: bool,
    /// `validateProgram()` found that it can run.
    pub validated: bool,
    pub link_attempted: bool,
    pub log: String,
    pub vs: Option<Arc<Compiled>>,
    pub fs: Option<Arc<Compiled>>,
    pub uniforms: Vec<UniformInfo>,
    /// Name (with and without `[0]`) → index into `uniforms`.
    pub uniform_lookup: HashMap<String, u32>,
    pub uniform_values: Vec<f32>,
    pub blocks: Vec<ProgramBlock>,
    pub attributes: Vec<AttributeInfo>,
    pub varying_links: Vec<VaryingLink>,
    pub vs_uniform_map: Vec<u32>,
    pub fs_uniform_map: Vec<u32>,
    pub vs_attrib_map: Vec<u32>,
    pub bound_attribs: HashMap<String, u32>,
    pub vs_varying_size: u32,
    pub fs_varying_size: u32,
    /// Fragment outputs: name → location.
    pub frag_outputs: Vec<(String, u32)>,
    /// `transformFeedbackVaryings` (applied at link).
    pub tf_varyings_pending: (Vec<String>, u32),
    pub tf_varyings: Vec<String>,
    pub tf_items: Vec<TfItem>,
    pub tf_mode: u32,
    /// The shaders as lane programs, compiled by the first draw.
    pub lanes: OnceLock<Result<LinkedLanes, String>>,
    /// The shaders on the graphics card, or why there are none.
    pub card: Option<Result<CardProgram, String>>,
}

/// Both stages of a linked program, ready to run.
pub struct LinkedLanes {
    pub vs: LaneProgram,
    pub fs: LaneProgram,
    /// Fragment inputs interpolated across a primitive: index into the
    /// vertex shader's varying results, fragment register.
    pub smooth: Vec<(usize, u32)>,
    /// The same for `flat` varyings.
    pub flat: Vec<(usize, u32)>,
}

impl LinkedLanes {
    fn compile(p: &Program) -> Result<LinkedLanes, String> {
        let (Some(vs), Some(fs)) = (&p.vs, &p.fs) else {
            return Err("the program is not linked".to_string());
        };
        let mut supplied = vec![false; fs.varying_slots as usize];
        for link in &p.varying_links {
            supplied[link.fs_off as usize..][..link.slots as usize].fill(true);
        }
        let fs = LaneProgram::compile(
            fs,
            &Wiring {
                uniforms: &p.fs_uniform_map,
                attribs: &[],
                varyings: supplied,
            },
        )?;
        // Vertex results nothing reads are not computed.
        let mut read = vec![!p.tf_varyings.is_empty(); vs.varying_slots as usize];
        let mut inputs = Vec::new();
        for (input, reg) in &fs.inputs {
            let Input::Varying(slot) = input else {
                continue;
            };
            let link = p
                .varying_links
                .iter()
                .find(|l| (l.fs_off..l.fs_off + l.slots).contains(slot));
            if let Some(l) = link {
                let from = l.vs_off + slot - l.fs_off;
                read[from as usize] = true;
                inputs.push((from, *reg, l.flat));
            }
        }
        let vs = LaneProgram::compile(
            vs,
            &Wiring {
                uniforms: &p.vs_uniform_map,
                attribs: &p.vs_attrib_map,
                varyings: read,
            },
        )?;
        let (mut smooth, mut flat) = (Vec::new(), Vec::new());
        for (from, reg, is_flat) in inputs {
            if let Some(i) = vs.varyings.iter().position(|(slot, _)| *slot == from) {
                if is_flat { &mut flat } else { &mut smooth }.push((i, reg));
            }
        }
        Ok(LinkedLanes {
            vs,
            fs,
            smooth,
            flat,
        })
    }
}

impl Program {
    pub fn lanes(&self) -> Result<&LinkedLanes, &str> {
        self.lanes
            .get_or_init(|| LinkedLanes::compile(self))
            .as_ref()
            .map_err(String::as_str)
    }

    pub fn new() -> Program {
        Program {
            vs_shader: 0,
            fs_shader: 0,
            linked: false,
            validated: false,
            link_attempted: false,
            log: String::new(),
            vs: None,
            fs: None,
            uniforms: Vec::new(),
            uniform_lookup: HashMap::new(),
            uniform_values: Vec::new(),
            blocks: Vec::new(),
            attributes: Vec::new(),
            varying_links: Vec::new(),
            vs_uniform_map: Vec::new(),
            fs_uniform_map: Vec::new(),
            vs_attrib_map: Vec::new(),
            bound_attribs: HashMap::new(),
            vs_varying_size: 0,
            fs_varying_size: 0,
            frag_outputs: Vec::new(),
            tf_varyings_pending: (Vec::new(), g::INTERLEAVED_ATTRIBS),
            tf_varyings: Vec::new(),
            tf_items: Vec::new(),
            tf_mode: g::INTERLEAVED_ATTRIBS,
            lanes: OnceLock::new(),
            card: None,
        }
    }

    /// The active uniform containing program slot `at`.
    pub fn uniform_at(&self, at: u32) -> Option<&UniformInfo> {
        self.uniforms
            .iter()
            .find(|u| at >= u.offset && at < u.offset + u.slots())
    }

    /// Resolve `getUniformLocation(name)` to a slot offset (blocks have no
    /// locations).
    pub fn uniform_location(&self, name: &str) -> Option<u32> {
        if let Some(&i) = self.uniform_lookup.get(name) {
            let u = &self.uniforms[i as usize];
            return u.block.is_none().then_some(u.offset);
        }
        // `name[i]` of an array.
        let (base, rest) = name.rsplit_once('[')?;
        let index: u32 = rest.strip_suffix(']')?.trim().parse().ok()?;
        let &i = self.uniform_lookup.get(base)?;
        let u = &self.uniforms[i as usize];
        if u.block.is_some() || index >= u.size || u.size <= 1 && index > 0 {
            return None;
        }
        Some(u.offset + index * u.base.slots() as u32)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Attachment {
    /// Texture level; `layer` is the cube face or array layer / 3D slice.
    Texture {
        id: u32,
        level: u32,
        layer: u32,
    },
    Renderbuffer(u32),
}

pub struct Framebuffer {
    pub colors: [Option<Attachment>; DRAW_BUFFERS],
    pub depth: Option<Attachment>,
    pub stencil: Option<Attachment>,
    pub draw_buffers: [u32; DRAW_BUFFERS],
    pub read_buffer: u32,
}

impl Framebuffer {
    pub fn new() -> Framebuffer {
        let mut draw_buffers = [g::NONE; DRAW_BUFFERS];
        draw_buffers[0] = g::COLOR_ATTACHMENT0;
        Framebuffer {
            colors: [None; DRAW_BUFFERS],
            depth: None,
            stencil: None,
            draw_buffers,
            read_buffer: g::COLOR_ATTACHMENT0,
        }
    }

    pub fn attachments(&self) -> impl Iterator<Item = Attachment> + '_ {
        self.colors
            .iter()
            .chain([&self.depth, &self.stencil])
            .filter_map(|a| *a)
    }
}

pub struct Renderbuffer {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub samples: u32,
    pub image: Option<Arc<Image>>,
}

pub struct Query {
    pub target: u32,
    pub result: u64,
    pub active: bool,
}

pub struct TransformFeedback {
    pub bindings: [IndexedBinding; TF_BINDINGS],
    pub active: bool,
    pub paused: bool,
    pub primitive_mode: u32,
    /// Bytes written per binding since `beginTransformFeedback`.
    pub written: [u64; TF_BINDINGS],
    pub program: u32,
}

impl TransformFeedback {
    pub fn new() -> TransformFeedback {
        TransformFeedback {
            bindings: [IndexedBinding::default(); TF_BINDINGS],
            active: false,
            paused: false,
            primitive_mode: 0,
            written: [0; TF_BINDINGS],
            program: 0,
        }
    }
}

pub type Berth = Box<dyn FnOnce() -> Option<Gpu>>;

pub struct GlContext {
    pub canvas: Arc<dyn CanvasService>,
    /// The graphics card, if the context is there.
    pub gpu: Option<Gpu>,
    /// Opens the card, for a context that may have it but did not need it yet
    /// ([`GlContext::board`]).
    pub berth: Option<Berth>,
    /// Makes what tells the page (from any thread) that a picture of the card
    /// arrived on the canvas.
    pub arrival: Option<super::Notices>,
    /// Why the context left the card.
    pub left: Option<String>,
    /// The canvas's surface in the canvas service (0: none yet).
    pub surface: u32,
    pub webgl2: bool,
    /// The drawing buffer.
    pub width: u32,
    pub height: u32,
    /// The canvas, which shows the drawing buffer stretched.
    shown: (u32, u32),
    pub iw: u32,
    pub ih: u32,
    pub sx: f32,
    pub sy: f32,
    pub alpha: bool,
    pub has_depth: bool,
    pub has_stencil: bool,
    pub antialias: bool,
    pub premultiplied_alpha: bool,
    pub preserve: bool,
    /// Default framebuffer: RGBA8 colour at the internal resolution. Behind
    /// `Self::samples` when antialiasing: see [`Self::resolve`].
    pub color: Arc<Image>,
    /// The antialiased colours draws go to.
    pub samples: Option<Arc<Image>>,
    /// `samples` holds something `color` lacks.
    pub unresolved: bool,
    /// Depth and stencil (with as many samples as the colours).
    pub depth_buf: Arc<Image>,
    /// Drawn to since the surface was last brought up to date.
    pub dirty: bool,
    /// Cleared after the page showed the last frame.
    pub blank: bool,
    /// Revision of the surface with the last frame, until the drawing buffer
    /// was cleared for it (0: nothing to wait for; [`card::UNDER_WAY`]).
    presented: Arc<AtomicU64>,
    pub state: GlState,
    pub buffers: IdMap<Buffer>,
    pub textures: IdMap<Texture>,
    pub samplers: IdMap<SamplerObject>,
    pub shaders: IdMap<Shader>,
    pub programs: IdMap<Program>,
    pub framebuffers: IdMap<Framebuffer>,
    pub renderbuffers: IdMap<Renderbuffer>,
    pub vaos: IdMap<VertexArray>,
    pub queries: IdMap<Query>,
    /// Active query per target.
    pub active_queries: IdMap<u32>,
    pub transform_feedbacks: IdMap<TransformFeedback>,
    pub extensions: HashSet<String>,
    pub next_object: u32,
    pub error: u32,
    /// Its place among the contexts of its tab.
    pub share: Arc<Share>,
    /// The running native allocates or frees (see [`Self::settle`]).
    pub metered: bool,
}

pub struct ContextOptions {
    pub webgl2: bool,
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub antialias: bool,
    pub premultiplied_alpha: bool,
    pub preserve: bool,
}

impl GlContext {
    /// Memory of the textures, renderbuffers and buffers (that of the
    /// drawing buffer is small: `MAX_INTERNAL_PIXELS`).
    fn bytes(&self) -> u64 {
        let textures = self
            .textures
            .values()
            .flat_map(|t| t.levels.iter().flatten());
        let renderbuffers = self.renderbuffers.values().filter_map(|r| r.image.as_ref());
        let images: u64 = textures.chain(renderbuffers).map(|i| i.bytes()).sum();
        let buffers: u64 = self.buffers.values().map(|b| b.data.len() as u64).sum();
        images + buffers
    }

    /// For the memory the running native allocates.
    pub fn room(&mut self) -> Room {
        self.metered = true;
        Room::new(&self.share, self.bytes())
    }

    /// After a native: tell the tab what it left allocated.
    pub fn settle(&mut self) {
        if std::mem::take(&mut self.metered) {
            self.share.set(self.bytes());
        }
        if let Some(gpu) = &self.gpu {
            gpu.trickle();
        }
    }

    pub fn new(
        share: Share,
        canvas: Arc<dyn CanvasService>,
        surface: u32,
        width: u32,
        height: u32,
        opts: &ContextOptions,
        berth: Option<Berth>,
    ) -> GlContext {
        let mut vaos = IdMap::default();
        vaos.insert(0, VertexArray::default());
        let mut transform_feedbacks = IdMap::default();
        transform_feedbacks.insert(0, TransformFeedback::new());
        let mut ctx = GlContext {
            share: Arc::new(share),
            metered: false,
            canvas,
            gpu: None,
            berth,
            arrival: None,
            left: None,
            surface,
            webgl2: opts.webgl2,
            width: 0,
            height: 0,
            shown: (0, 0),
            iw: 0,
            ih: 0,
            sx: 1.0,
            sy: 1.0,
            alpha: opts.alpha,
            has_depth: opts.depth,
            has_stencil: opts.stencil,
            antialias: opts.antialias,
            premultiplied_alpha: opts.premultiplied_alpha,
            preserve: opts.preserve,
            color: Arc::new(Image::empty(tex::e::RGBA8)),
            samples: None,
            unresolved: false,
            depth_buf: Arc::new(Image::empty(if opts.stencil {
                tex::e::DEPTH24_STENCIL8
            } else {
                tex::e::DEPTH_COMPONENT24
            })),
            dirty: false,
            blank: false,
            presented: Arc::default(),
            state: GlState::new([0; 4]),
            buffers: IdMap::default(),
            textures: IdMap::default(),
            samplers: IdMap::default(),
            shaders: IdMap::default(),
            programs: IdMap::default(),
            framebuffers: IdMap::default(),
            renderbuffers: IdMap::default(),
            vaos,
            queries: IdMap::default(),
            active_queries: IdMap::default(),
            transform_feedbacks,
            extensions: HashSet::new(),
            next_object: 1,
            error: 0,
        };
        ctx.resize(width, height);
        ctx.state.viewport = [0, 0, ctx.width as i32, ctx.height as i32];
        ctx.state.scissor = ctx.state.viewport;
        ctx
    }

    /// Something is about to be made or drawn: from here on on the card, if
    /// the context may have it. Whether it went there now. (Until then there
    /// is only state, which stays here, and a blank drawing buffer. Scripts
    /// that only ask what a context can do would start the driver, 50 MB, for
    /// nothing.)
    pub fn board(&mut self) -> bool {
        let Some(gpu) = self.berth.take().and_then(|open| open()) else {
            return false;
        };
        self.gpu = Some(gpu);
        self.allocate(self.color.format, self.width, self.height);
        true
    }

    /// The canvas has a new size: so has the drawing buffer, which has at
    /// least one pixel and at most what a texture may have. (Viewport and
    /// scissor box stay as they are.)
    pub fn resize(&mut self, width: u32, height: u32) {
        self.shown = (width, height);
        let side = |v: u32| v.clamp(1, super::api::MAX_TEXTURE_SIZE);
        self.allocate(self.color.format, side(width), side(height));
    }

    /// `drawingBufferStorage()`; `false`: with an error.
    pub fn storage(&mut self, format: u32, width: u32, height: u32) -> bool {
        let has = |name| self.extensions.contains(name);
        let known = match format {
            tex::e::RGBA8 => true,
            tex::e::SRGB8_ALPHA8 => self.webgl2 || has("EXT_sRGB"),
            tex::e::RGBA16F => has("EXT_color_buffer_float") || has("EXT_color_buffer_half_float"),
            _ => false,
        };
        let sides = 1..=super::api::MAX_TEXTURE_SIZE;
        let Some(format) = tex::info(format).filter(|_| known) else {
            self.set_error(g::INVALID_ENUM);
            return false;
        };
        if !sides.contains(&width) || !sides.contains(&height) {
            self.set_error(g::INVALID_VALUE);
            return false;
        }
        self.allocate(format, width, height);
        true
    }

    fn allocate(&mut self, format: Format, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        let (iw, ih) = match &self.gpu {
            Some(_) => (width, height),
            None => internal_size(width, height),
        };
        self.iw = iw;
        self.ih = ih;
        self.sx = iw as f32 / width as f32;
        self.sy = ih as f32 / height as f32;
        let mut samples = if self.antialias { ANTIALIAS_SAMPLES } else { 1 };
        if let Some(gpu) = &self.gpu {
            samples = samples.min(gpu.card.samples[0]);
            if u64::from(iw) * u64::from(ih) > MAX_ANTIALIASED {
                samples = 1;
            }
        }
        let place = Place::of(self, None);
        let plane = |format, samples| {
            // (At most `MAX_INTERNAL_PIXELS`, or what the card takes.)
            place
                .target(format, iw, ih, samples, !self.alpha)
                .expect("a drawing buffer")
        };
        self.color = Arc::new(plane(format, 1));
        self.samples = (samples > 1).then(|| Arc::new(plane(format, samples)));
        self.unresolved = false;
        self.depth_buf = Arc::new(plane(self.depth_buf.format, samples));
        self.presented = Arc::default();
        self.dirty = true;
    }

    /// A drawing buffer as large as before, here instead of on the card.
    pub fn reallocate(&mut self) {
        self.allocate(self.color.format, self.width, self.height);
    }

    pub fn next_id(&mut self) -> u32 {
        let id = self.next_object;
        self.next_object = self.next_object.wrapping_add(1).max(1);
        id
    }

    pub fn vao(&self) -> &VertexArray {
        self.vaos
            .get(&self.state.vao)
            .or_else(|| self.vaos.get(&0))
            .expect("default vertex array")
    }

    pub fn vao_mut(&mut self) -> &mut VertexArray {
        let id = if self.vaos.contains_key(&self.state.vao) {
            self.state.vao
        } else {
            0
        };
        self.vaos.get_mut(&id).expect("default vertex array")
    }

    pub fn set_error(&mut self, error: u32) {
        if self.error == g::NO_ERROR {
            self.error = error;
        }
    }

    /// Texture bound to `target` on the active unit (cube faces resolve to
    /// the cube map).
    pub fn bound_texture(&self, target: u32) -> u32 {
        let target = if (g::TEXTURE_CUBE_MAP_POSITIVE_X..=g::TEXTURE_CUBE_MAP_NEGATIVE_Z)
            .contains(&target)
        {
            g::TEXTURE_CUBE_MAP
        } else {
            target
        };
        let Some(dim) = dim_of_target(target) else {
            return 0;
        };
        self.state.texture_bindings[self.state.texture_unit()][dim.index()]
    }

    /// Buffer bound to a (non-indexed) target.
    pub fn bound_buffer(&self, target: u32) -> Option<u32> {
        Some(match target {
            g::ARRAY_BUFFER => self.state.array_buffer,
            g::ELEMENT_ARRAY_BUFFER => self.vao().element_buffer,
            g::COPY_READ_BUFFER if self.webgl2 => self.state.copy_read_buffer,
            g::COPY_WRITE_BUFFER if self.webgl2 => self.state.copy_write_buffer,
            g::PIXEL_PACK_BUFFER if self.webgl2 => self.state.pixel_pack_buffer,
            g::PIXEL_UNPACK_BUFFER if self.webgl2 => self.state.pixel_unpack_buffer,
            g::UNIFORM_BUFFER if self.webgl2 => self.state.uniform_buffer,
            g::TRANSFORM_FEEDBACK_BUFFER if self.webgl2 => self.state.transform_feedback_buffer,
            _ => return None,
        })
    }

    pub fn framebuffer_binding(&self, target: u32) -> Option<u32> {
        match target {
            g::FRAMEBUFFER | g::DRAW_FRAMEBUFFER => Some(self.state.draw_framebuffer),
            g::READ_FRAMEBUFFER if self.webgl2 => Some(self.state.read_framebuffer),
            _ => None,
        }
    }

    /// Image and layer an attachment refers to (cloned handle).
    pub fn attachment_image(&self, a: Attachment) -> Option<(Arc<Image>, u32)> {
        match a {
            Attachment::Texture { id, level, layer } => self
                .textures
                .get(&id)?
                .level(level)
                .map(|img| (img.clone(), layer)),
            Attachment::Renderbuffer(id) => {
                self.renderbuffers.get(&id)?.image.clone().map(|i| (i, 0))
            }
        }
    }

    /// Samples of an attachment, 0 when it is not multisampled.
    fn attachment_samples(&self, a: Attachment) -> u32 {
        match a {
            Attachment::Texture { .. } => 0,
            Attachment::Renderbuffer(id) => self.renderbuffers.get(&id).map_or(0, |r| r.samples),
        }
    }

    /// `SAMPLES` of a framebuffer.
    pub fn framebuffer_samples(&self, id: u32) -> u32 {
        if id == 0 {
            return self.samples.as_ref().map_or(0, |s| s.samples);
        }
        let fb = self.framebuffers.get(&id);
        let first = fb.and_then(|fb| fb.attachments().next());
        first.map_or(0, |a| self.attachment_samples(a))
    }

    pub fn attachment_format(&self, a: Attachment) -> Option<Format> {
        self.attachment_image(a).map(|(i, _)| i.format)
    }

    /// Take an attachment's image out for rendering (copy-on-write when
    /// shared with samplers); give it back with [`Self::put_attachment`].
    pub fn take_attachment(&mut self, a: Attachment) -> Option<Arc<Image>> {
        match a {
            Attachment::Texture { id, level, .. } => self
                .textures
                .get_mut(&id)?
                .levels
                .get_mut(level as usize)?
                .take(),
            Attachment::Renderbuffer(id) => self.renderbuffers.get_mut(&id)?.image.take(),
        }
    }

    pub fn put_attachment(&mut self, a: Attachment, image: Arc<Image>) {
        match a {
            Attachment::Texture { id, level, .. } => {
                if let Some(slot) = self
                    .textures
                    .get_mut(&id)
                    .and_then(|t| t.levels.get_mut(level as usize))
                {
                    *slot = Some(image);
                }
            }
            Attachment::Renderbuffer(id) => {
                if let Some(rb) = self.renderbuffers.get_mut(&id) {
                    rb.image = Some(image);
                }
            }
        }
    }

    /// Framebuffer completeness (`checkFramebufferStatus`).
    pub fn framebuffer_status(&self, id: u32) -> u32 {
        if id == 0 {
            return g::FRAMEBUFFER_COMPLETE;
        }
        let Some(fb) = self.framebuffers.get(&id) else {
            return g::FRAMEBUFFER_COMPLETE;
        };
        let float_ok = self.extensions.contains("EXT_color_buffer_float")
            || self.extensions.contains("WEBGL_color_buffer_float");
        let half_ok = float_ok || self.extensions.contains("EXT_color_buffer_half_float");
        let mut size: Option<(u32, u32)> = None;
        let mut any = false;
        for (i, slot) in fb
            .colors
            .iter()
            .map(|a| (0, a))
            .chain([(1, &fb.depth), (2, &fb.stencil)])
        {
            let Some(a) = slot else {
                continue;
            };
            let Some((img, layer)) = self.attachment_image(*a) else {
                return g::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            };
            if img.w == 0 || img.h == 0 || layer >= img.d {
                return g::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            let f = img.format;
            let ok = match i {
                0 => {
                    f.renderable
                        || (f.float_renderable
                            && (float_ok
                                || (half_ok
                                    && matches!(
                                        f.internal,
                                        tex::e::RGBA16F | tex::e::RG16F | tex::e::R16F
                                    ))))
                }
                1 => f.is_depth(),
                _ => f.has_stencil(),
            };
            if !ok {
                return g::FRAMEBUFFER_INCOMPLETE_ATTACHMENT;
            }
            match size {
                None => size = Some((img.w, img.h)),
                Some(s) if s != (img.w, img.h) => {
                    // WebGL 2 keeps WebGL 1's equal-size rule.
                    return g::FRAMEBUFFER_INCOMPLETE_DIMENSIONS;
                }
                _ => {}
            }
            any = true;
        }
        if let (Some(d), Some(s)) = (fb.depth, fb.stencil)
            && d != s
        {
            return g::FRAMEBUFFER_UNSUPPORTED;
        }
        if !any {
            return g::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
        }
        let samples = self.framebuffer_samples(id);
        if fb
            .attachments()
            .any(|a| self.attachment_samples(a) != samples)
        {
            return g::FRAMEBUFFER_INCOMPLETE_MULTISAMPLE;
        }
        g::FRAMEBUFFER_COMPLETE
    }

    /// Size of a framebuffer (default: canvas size).
    pub fn framebuffer_size(&self, id: u32) -> (u32, u32) {
        if id == 0 {
            return (self.width, self.height);
        }
        let Some(fb) = self.framebuffers.get(&id) else {
            return (0, 0);
        };
        fb.attachments()
            .find_map(|a| self.attachment_image(a).map(|(i, _)| (i.w, i.h)))
            .unwrap_or((0, 0))
    }

    /// A complete texture on `unit` for `dim` as a sampler (with the bound
    /// sampler object's parameters), or `None` when incomplete.
    pub fn sampler_for(&self, unit: usize, dim: Dim) -> Option<SamplerSpec> {
        let id = self.state.texture_bindings.get(unit)?[dim.index()];
        let t = self.textures.get(&id)?;
        let so = self.samplers.get(&self.state.sampler_bindings[unit]);
        let (min_filter, mag_filter, wrap, min_lod, max_lod, compare_mode, compare_func) = match so
        {
            Some(s) => (
                s.min_filter,
                s.mag_filter,
                s.wrap,
                s.min_lod,
                s.max_lod,
                s.compare_mode,
                s.compare_func,
            ),
            None => (
                t.min_filter,
                t.mag_filter,
                t.wrap,
                t.min_lod,
                t.max_lod,
                t.compare_mode,
                t.compare_func,
            ),
        };
        let max_anisotropy = so.map_or(t.max_anisotropy, |s| s.max_anisotropy);
        let base = t.base_level as usize;
        let first = t.level(t.base_level)?;
        if first.w == 0 || first.h == 0 {
            return None;
        }
        if dim == Dim::Cube && (first.w != first.h || first.d < 6) {
            return None;
        }
        let integer = first.format.is_integer();
        let depth = first.format.is_depth();
        let mut levels = vec![first.clone()];
        let wants_mips = Texture::is_mipmap_filter(min_filter);
        if wants_mips {
            let last = match t.immutable_levels {
                Some(n) => (n as usize).saturating_sub(1).min(t.max_level as usize),
                None => t.max_level as usize,
            };
            let (mut w, mut h, mut d) = (first.w, first.h, first.d);
            let mut level = base;
            while level < last && (w > 1 || h > 1 || (dim == Dim::D3 && d > 1)) {
                w = (w / 2).max(1);
                h = (h / 2).max(1);
                if dim == Dim::D3 {
                    d = (d / 2).max(1);
                }
                level += 1;
                match t.level(level as u32) {
                    Some(img)
                        if img.w == w && img.h == h && img.d == d && img.format == first.format =>
                    {
                        levels.push(img.clone());
                    }
                    _ => return None,
                }
            }
        }
        // Integer textures and depth textures without comparison only
        // filter with NEAREST (otherwise incomplete in GL ES 3).
        let nearest_only = integer || (depth && compare_mode != g::COMPARE_REF_TO_TEXTURE);
        if nearest_only
            && (mag_filter != tex::e::NEAREST
                || !matches!(min_filter, tex::e::NEAREST | tex::e::NEAREST_MIPMAP_NEAREST))
        {
            if integer {
                return None;
            }
            if depth && self.webgl2 {
                return None;
            }
        }
        Some(SamplerSpec {
            levels,
            dim,
            min_filter,
            mag_filter,
            wrap,
            min_lod,
            max_lod,
            max_anisotropy,
            compare: (compare_mode == g::COMPARE_REF_TO_TEXTURE).then_some(compare_func),
        })
    }

    /// The drawing buffer after its frame was shown or taken.
    fn clear_drawing_buffer(&mut self) {
        self.unresolved = false;
        self.presented = Arc::default();
        self.dirty = false;
        self.blank = true;
        if self.gpu.is_some() {
            card::clear_drawing_buffer(self);
            return;
        }
        for image in [Some(&mut self.color), self.samples.as_mut()] {
            match image.map(|i| &mut Arc::make_mut(i).data) {
                Some(Texels::U8(c)) => c.fill(0),
                Some(Texels::F32(c)) => c.fill(0.0),
                _ => {}
            }
        }
        let depth = Arc::make_mut(&mut self.depth_buf);
        if let Texels::F32(d) = &mut depth.data {
            d.fill(1.0);
        }
        depth.stencil.fill(0);
    }

    /// Before anything uses the drawing buffer: without
    /// `preserveDrawingBuffer` it is cleared once the page showed its frame.
    /// (A canvas that is never shown keeps it, as in Chrome.)
    pub fn settle_frame(&mut self) {
        if self.preserve || self.dirty {
            return;
        }
        let mut presented = self.presented.load(Ordering::Acquire);
        if presented == card::UNDER_WAY {
            // (A canvas the page shows will show this picture, too.)
            if self.canvas.shown(self.surface) > 0 {
                self.clear_drawing_buffer();
                return;
            }
            if let Some(gpu) = &self.gpu {
                gpu.card.settle();
            }
            presented = self.presented.load(Ordering::Acquire);
        }
        let arrived = presented != 0 && presented != card::UNDER_WAY;
        if arrived && self.canvas.shown(self.surface) >= presented {
            self.clear_drawing_buffer();
        }
    }

    /// The default framebuffer was drawn to.
    pub fn drawn(&mut self) {
        self.dirty = true;
        self.blank = false;
        self.unresolved = self.samples.is_some();
    }

    /// Bring `color` up to date with the samples.
    pub fn resolve(&mut self) {
        if std::mem::take(&mut self.unresolved)
            && let Some(samples) = &self.samples
        {
            if self.gpu.is_some() {
                card::resolve(&self.color, samples);
                return;
            }
            Arc::make_mut(&mut self.color).resolve_from(samples);
        }
    }

    /// Copy the drawing buffer into `surface`; returns its new revision (0:
    /// it does not fit).
    fn write_frame(&mut self, surface: u32) -> u64 {
        self.resolve();
        let bytes: Vec<u8>;
        let color = match &self.color.data {
            Texels::U8(color) => color,
            Texels::F32(color) => {
                bytes = color.iter().map(|v| (v * 255.0).round() as u8).collect();
                &bytes
            }
        };
        let (w, h) = (self.shown.0 as usize, self.shown.1 as usize);
        let (iw, ih) = (self.iw as usize, self.ih as usize);
        if surface == 0 || color.is_empty() {
            return 0;
        }
        // Internal column of each canvas column.
        let columns: Vec<usize> = if iw == w {
            Vec::new()
        } else {
            let column = |x| ((x as f64 + 0.5) * iw as f64 / w as f64) as usize;
            (0..w).map(|x| column(x).min(iw - 1) * 4).collect()
        };
        self.canvas.write(surface, &mut |out| {
            if out.len() != w * h * 4 {
                return;
            }
            for (y, out) in out.chunks_exact_mut(w * 4).enumerate() {
                // The drawing buffer's row 0 is at the bottom.
                let from = if ih == h {
                    y
                } else {
                    (((y as f64 + 0.5) * ih as f64 / h as f64) as usize).min(ih - 1)
                };
                let row = &color[(ih - 1 - from) * iw * 4..][..iw * 4];
                if columns.is_empty() {
                    out.copy_from_slice(row);
                } else {
                    for (px, at) in out.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
                        px.copy_from_slice(&row[*at..at + 4]);
                    }
                }
                let pixels = out.as_chunks_mut::<4>().0;
                if !self.alpha {
                    pixels.iter_mut().for_each(|px| px[3] = 255);
                } else if self.premultiplied_alpha {
                    // (Brighter colours than the alpha allows would add light
                    // where the page paints them.)
                    for [r, g, b, a] in pixels {
                        (*r, *g, *b) = ((*r).min(*a), (*g).min(*a), (*b).min(*a));
                    }
                } else {
                    for [r, g, b, a] in pixels {
                        let by = |c: u8| ((u32::from(c) * u32::from(*a) + 127) / 255) as u8;
                        (*r, *g, *b) = (by(*r), by(*g), by(*b));
                    }
                }
            }
        })
    }

    /// After a task that drew: show the frame on the canvas's surface.
    pub fn upload(&mut self) -> bool {
        if !self.dirty || self.surface == 0 {
            return false;
        }
        self.dirty = false;
        if self.gpu.is_some() {
            self.resolve();
            let arrived = self.arrival.as_ref().map(|make| make());
            card::show(self, self.surface, self.shown, &self.presented, arrived);
            return false;
        }
        let revision = self.write_frame(self.surface);
        self.presented.store(revision, Ordering::Release);
        revision != 0
    }

    /// Something reads the canvas: bring its surface up to date. `false`:
    /// the drawing buffer is empty although the surface still shows the last
    /// frame.
    pub fn frame(&mut self) -> bool {
        self.settle_frame();
        self.upload();
        if let Some(gpu) = &self.gpu {
            gpu.card.settle();
        }
        !self.blank
    }

    /// Move the drawing buffer into `surface` (`transferToImageBitmap`).
    pub fn take_frame(&mut self, surface: u32) {
        self.settle_frame();
        if let Some(gpu) = &self.gpu {
            let samples = self.samples.as_ref().filter(|_| self.unresolved);
            if let Some(samples) = samples {
                card::resolve(&self.color, samples);
            }
            card::show(self, surface, self.shown, &Arc::default(), None);
            gpu.card.settle();
        } else {
            self.write_frame(surface);
        }
        self.clear_drawing_buffer();
    }
}

/// Samples of an antialiased drawing buffer (Chrome's `SAMPLES`).
const ANTIALIAS_SAMPLES: u32 = 4;
/// Pixels of the largest antialiased one on the graphics card.
const MAX_ANTIALIASED: u64 = 4096 * 2304;

/// A sampler with its level images held for the duration of a draw.
pub struct SamplerSpec {
    pub levels: Vec<Arc<Image>>,
    pub dim: Dim,
    pub min_filter: u32,
    pub mag_filter: u32,
    pub wrap: [u32; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    pub max_anisotropy: f32,
    pub compare: Option<u32>,
}

impl SamplerSpec {
    pub fn view(&self) -> tex::Sampler<'_> {
        tex::Sampler {
            levels: self.levels.iter().map(|l| l.as_ref()).collect(),
            dim: self.dim,
            min_filter: self.min_filter,
            mag_filter: self.mag_filter,
            wrap: self.wrap,
            min_lod: self.min_lod,
            max_lod: self.max_lod,
            max_anisotropy: self.max_anisotropy,
            compare: self.compare,
        }
    }
}

pub fn internal_size(width: u32, height: u32) -> (u32, u32) {
    let pixels = u64::from(width) * u64::from(height);
    if pixels <= MAX_INTERNAL_PIXELS || width == 0 || height == 0 {
        return (width, height);
    }
    let scale = (MAX_INTERNAL_PIXELS as f64 / pixels as f64).sqrt();
    (
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    )
}

/// Compile one shader stage.
pub fn compile_shader(source: &str, stage: Stage) -> (Option<Arc<Compiled>>, String) {
    match glsl::compile(source, stage) {
        Ok(compiled) => (Some(Arc::new(compiled)), String::new()),
        Err(message) => (None, format!("ERROR: 0:1: {message}\n")),
    }
}

/// Flatten a (possibly struct/array) uniform declaration into active
/// uniform leaves.
fn flatten_uniform(shader: &Compiled, name: &str, ty: Ty, offset: u32, out: &mut Vec<UniformInfo>) {
    if ty.is_struct() {
        let Some(def) = shader.structs.get(ty.struct_id as usize) else {
            return;
        };
        let per = ty.elem().slots() as u32;
        let count = if ty.is_array() { ty.array } else { 1 };
        for i in 0..count {
            let prefix = if ty.is_array() {
                format!("{name}[{i}]")
            } else {
                name.to_string()
            };
            for (field, fty, foff) in &def.fields {
                flatten_uniform(
                    shader,
                    &format!("{prefix}.{field}"),
                    *fty,
                    offset + i * per + foff,
                    out,
                );
            }
        }
        return;
    }
    out.push(UniformInfo {
        name: if ty.is_array() {
            format!("{name}[0]")
        } else {
            name.to_string()
        },
        base: ty.base,
        size: ty.array.max(1),
        offset,
        block: None,
        block_offset: 0,
        array_stride: 0,
        matrix_stride: 0,
    });
}

/// What transform feedback captures for `name`: a vertex output or a
/// built-in (single array elements are refused, as by ANGLE).
fn feedback_item(vs: &Compiled, name: &str) -> Option<TfItem> {
    match name {
        "gl_Position" => Some(TfItem::Position),
        "gl_PointSize" => Some(TfItem::PointSize),
        _ => {
            let v = vs.varyings.iter().find(|v| v.name == name)?;
            Some(TfItem::Varying(v.off, v.ty.slots() as u32))
        }
    }
}

fn fail(program: &mut Program, log: String) {
    program.linked = false;
    program.log = log;
}

/// Link a program from its (already compiled) shaders.
pub fn link_program(program: &mut Program) {
    program.link_attempted = true;
    program.validated = false;
    let (Some(vs), Some(fs)) = (program.vs.clone(), program.fs.clone()) else {
        return fail(
            program,
            "program must have a vertex and a fragment shader".to_string(),
        );
    };
    if fs.stage != Stage::Fragment || vs.stage != Stage::Vertex {
        return fail(
            program,
            "attached shaders have the wrong stages".to_string(),
        );
    }
    if vs.version != fs.version {
        return fail(
            program,
            "ERROR: Shader versions of the vertex and fragment shaders differ".to_string(),
        );
    }
    // Uniform storage: one contiguous range per declaration name.
    let mut decl_offsets: HashMap<String, (u32, Ty)> = HashMap::new();
    let mut uniforms: Vec<UniformInfo> = Vec::new();
    let mut total = 0u32;
    for shader in [vs.as_ref(), fs.as_ref()] {
        for decl in &shader.uniforms {
            if let Some((_, ty)) = decl_offsets.get(&decl.name) {
                if ty.base.slots() != decl.ty.base.slots()
                    || ty.array != decl.ty.array
                    || (!ty.is_struct() && ty.base != decl.ty.base)
                {
                    return fail(
                        program,
                        format!("uniform '{}' has different types", decl.name),
                    );
                }
                continue;
            }
            decl_offsets.insert(decl.name.clone(), (total, decl.ty));
            if decl.block.is_none() {
                flatten_uniform(shader, &decl.name, decl.ty, total, &mut uniforms);
            }
            total += decl.ty.slots() as u32;
        }
    }
    let mut vs_map = vec![0u32; vs.uniform_slots as usize];
    let mut fs_map = vec![0u32; fs.uniform_slots as usize];
    for (shader, map) in [(vs.as_ref(), &mut vs_map), (fs.as_ref(), &mut fs_map)] {
        for decl in &shader.uniforms {
            if let Some(&(off, _)) = decl_offsets.get(&decl.name) {
                for i in 0..decl.ty.slots() {
                    if let Some(slot) = map.get_mut(decl.off as usize + i) {
                        *slot = off + i as u32;
                    }
                }
            }
        }
    }
    // Uniform blocks, merged by name; members become active uniforms.
    let mut blocks: Vec<ProgramBlock> = Vec::new();
    for (shader, map, vertex) in [(vs.as_ref(), &vs_map, true), (fs.as_ref(), &fs_map, false)] {
        for block in &shader.uniform_blocks {
            if let Some(existing) = blocks.iter_mut().find(|b| b.name == block.name) {
                if existing.size != block.size {
                    return fail(
                        program,
                        format!("uniform block '{}' differs between shaders", block.name),
                    );
                }
                if vertex {
                    existing.vertex = true;
                } else {
                    existing.fragment = true;
                }
                continue;
            }
            let index = blocks.len() as u32;
            let mut members = Vec::new();
            for m in &block.members {
                members.push(uniforms.len() as u32);
                // Slot of the member: the leaf at its byte offset.
                let slot = block
                    .leaves
                    .iter()
                    .find(|l| l.byte == m.offset)
                    .map(|l| map.get(l.slot as usize).copied().unwrap_or(0))
                    .unwrap_or(0);
                uniforms.push(UniformInfo {
                    name: m.name.clone(),
                    base: m.base,
                    size: m.size,
                    offset: slot,
                    block: Some(index),
                    block_offset: m.offset,
                    array_stride: m.array_stride,
                    matrix_stride: m.matrix_stride,
                });
            }
            let leaves = block
                .leaves
                .iter()
                .map(|l| BlockLeaf {
                    slot: map.get(l.slot as usize).copied().unwrap_or(0),
                    ..*l
                })
                .collect();
            blocks.push(ProgramBlock {
                name: block.name.clone(),
                size: block.size,
                binding: 0,
                members,
                leaves,
                vertex,
                fragment: !vertex,
            });
        }
    }
    let mut lookup = HashMap::new();
    for (i, u) in uniforms.iter().enumerate() {
        lookup.insert(u.name.clone(), i as u32);
        if let Some(base) = u.name.strip_suffix("[0]") {
            lookup.entry(base.to_string()).or_insert(i as u32);
        }
    }
    // Attributes: explicit locations (layout or bindAttribLocation), then
    // the lowest free locations (matrices take one per column).
    let mut used = [false; ATTRIB_SLOTS];
    let mut locations = vec![None; vs.attributes.len()];
    for (i, decl) in vs.attributes.iter().enumerate() {
        let explicit = decl
            .location
            .or_else(|| program.bound_attribs.get(&decl.name).copied());
        if let Some(loc) = explicit {
            let n = decl.ty.base.mat_dims().0.max(1);
            if loc as usize + n > ATTRIB_SLOTS {
                return fail(
                    program,
                    format!("attribute '{}' location out of range", decl.name),
                );
            }
            for k in 0..n {
                used[loc as usize + k] = true;
            }
            locations[i] = Some(loc);
        }
    }
    program.attributes.clear();
    program.vs_attrib_map = vec![0; vs.attributes.len()];
    for (i, decl) in vs.attributes.iter().enumerate() {
        let n = decl.ty.base.mat_dims().0.max(1);
        let location = match locations[i] {
            Some(l) => l,
            None => {
                let Some(start) = (0..=ATTRIB_SLOTS - n).find(|&s| (s..s + n).all(|k| !used[k]))
                else {
                    return fail(program, "too many vertex attributes".to_string());
                };
                used[start..start + n].fill(true);
                start as u32
            }
        };
        program.attributes.push(AttributeInfo {
            name: decl.name.clone(),
            base: decl.ty.base,
            size: decl.ty.array.max(1),
            location,
        });
        program.vs_attrib_map[i] = location;
    }
    // Varyings must agree by name and type.
    let mut links = Vec::new();
    for fdecl in &fs.varyings {
        // Browsers accept fragment varyings the vertex shader does not
        // declare when they are unused; three.js relies on that for unused
        // `vNormal`/`vViewPosition` declarations.
        let Some(vdecl) = vs.varyings.iter().find(|v| v.name == fdecl.name) else {
            continue;
        };
        if vdecl.ty != fdecl.ty {
            return fail(
                program,
                format!("varying '{}' has different types", fdecl.name),
            );
        }
        links.push(VaryingLink {
            vs_off: vdecl.off,
            fs_off: fdecl.off,
            slots: fdecl.ty.slots() as u32,
            flat: fdecl.flat || vdecl.flat,
        });
    }
    if links.iter().map(|l| l.slots).sum::<u32>() > 4 * MAX_VARYING_VECTORS {
        return fail(program, "too many varyings".to_string());
    }
    // Transform feedback varyings must exist in the vertex shader.
    let (tf_names, tf_mode) = program.tf_varyings_pending.clone();
    let mut tf_items = Vec::with_capacity(tf_names.len());
    for name in &tf_names {
        let Some(item) = feedback_item(&vs, name) else {
            return fail(
                program,
                format!("transform feedback varying '{name}' is not a vertex output"),
            );
        };
        tf_items.push(item);
    }
    let (count, most) = (
        tf_items.iter().map(|i| i.slots()).sum::<u32>(),
        tf_items.iter().map(|i| i.slots()).max().unwrap_or(0),
    );
    if tf_mode == g::SEPARATE_ATTRIBS && (tf_items.len() > TF_BINDINGS || most > 4)
        || tf_mode != g::SEPARATE_ATTRIBS && count > MAX_FEEDBACK_COMPONENTS
    {
        return fail(program, "too much transform feedback output".to_string());
    }
    program.tf_items = tf_items;
    program.tf_varyings = tf_names;
    program.tf_mode = tf_mode;
    program.frag_outputs = fs
        .frag_outputs
        .iter()
        .map(|(name, o)| (name.clone(), o.location))
        .collect();
    // Keep uniform values of a relink only when the layout matches.
    let mut values = vec![0.0; total as usize];
    if program.uniform_values.len() == values.len() {
        values.copy_from_slice(&program.uniform_values);
    }
    program.uniforms = uniforms;
    program.uniform_lookup = lookup;
    program.uniform_values = values;
    program.blocks = blocks;
    program.vs_uniform_map = vs_map;
    program.fs_uniform_map = fs_map;
    program.varying_links = links;
    program.vs_varying_size = vs.varying_slots;
    program.fs_varying_size = fs.varying_slots;
    program.vs = Some(vs);
    program.fs = Some(fs);
    program.lanes = OnceLock::new();
    program.card = None;
    program.linked = true;
    program.log = String::new();
}

/// GL type enum of a uniform/attribute type (`getActiveUniform().type`).
pub fn gl_type_of(base: Base) -> u32 {
    use super::vm::SamplerRet;
    match base {
        Base::Float => 0x1406,
        Base::Vec2 => 0x8B50,
        Base::Vec3 => 0x8B51,
        Base::Vec4 => 0x8B52,
        Base::Int => 0x1404,
        Base::IVec2 => 0x8B53,
        Base::IVec3 => 0x8B54,
        Base::IVec4 => 0x8B55,
        Base::UInt => 0x1405,
        Base::UVec2 => 0x8DC6,
        Base::UVec3 => 0x8DC7,
        Base::UVec4 => 0x8DC8,
        Base::Bool => 0x8B56,
        Base::BVec2 => 0x8B57,
        Base::BVec3 => 0x8B58,
        Base::BVec4 => 0x8B59,
        Base::Mat2 => 0x8B5A,
        Base::Mat3 => 0x8B5B,
        Base::Mat4 => 0x8B5C,
        Base::Mat2x3 => 0x8B65,
        Base::Mat2x4 => 0x8B66,
        Base::Mat3x2 => 0x8B67,
        Base::Mat3x4 => 0x8B68,
        Base::Mat4x2 => 0x8B69,
        Base::Mat4x3 => 0x8B6A,
        Base::Sampler(k) => match (k.dim, k.ret, k.shadow) {
            (Dim::D2, _, true) => 0x8B62,
            (Dim::Cube, _, true) => 0x8DC5,
            (Dim::Array, _, true) => 0x8DC4,
            (Dim::D2, SamplerRet::Float, _) => 0x8B5E,
            (Dim::D3, SamplerRet::Float, _) => 0x8B5F,
            (Dim::Cube, SamplerRet::Float, _) => 0x8B60,
            (Dim::Array, SamplerRet::Float, _) => 0x8DC1,
            (Dim::D2, SamplerRet::Int, _) => 0x8DCA,
            (Dim::D3, SamplerRet::Int, _) => 0x8DCB,
            (Dim::Cube, SamplerRet::Int, _) => 0x8DCC,
            (Dim::Array, SamplerRet::Int, _) => 0x8DCF,
            (Dim::D2, SamplerRet::UInt, _) => 0x8DD2,
            (Dim::D3, SamplerRet::UInt, _) => 0x8DD3,
            (Dim::Cube, SamplerRet::UInt, _) => 0x8DD4,
            (Dim::Array, SamplerRet::UInt, _) => 0x8DD7,
        },
        Base::Void | Base::Struct(_) => 0,
    }
}
