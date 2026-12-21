//! CPU rasterizer: vertex shading (instanced), primitive assembly with
//! primitive restart, near/far and guard-band clipping, perspective-correct
//! fragment interpolation (flat varyings from the provoking vertex),
//! stencil and depth tests, blending into several colour targets, and
//! transform feedback capture.
//!
//! Render targets are GL-oriented: row 0 is window y = 0 (the bottom). The
//! default framebuffer may render at a reduced internal resolution (see
//! [`super::state::MAX_INTERNAL_PIXELS`]); `scale_x/y` map canvas pixels to
//! internal pixels. Edge functions use 8-bit sub-pixel fixed point, so
//! shared edges are hit exactly once.

use std::collections::HashMap;

use super::state::{
    ATTRIB_SLOTS, AttribPointer, Buffer, GlState, Program, StencilFace, VertexArray, g,
};
use super::tex::{self, Format, Kind, Sampler};
use super::vm::{FragInputs, Vm, run_quad};

pub enum TargetData<'a> {
    U8(&'a mut [u8]),
    F32(&'a mut [f32]),
}

pub struct ColorTarget<'a> {
    pub data: TargetData<'a>,
    pub format: Format,
}

/// Where fragments go: colour targets indexed by fragment output location
/// (draw buffer), plus optional depth and stencil planes.
pub struct Targets<'a> {
    pub colors: Vec<Option<ColorTarget<'a>>>,
    pub depth: Option<&'a mut [f32]>,
    pub stencil: Option<&'a mut [u8]>,
    pub width: u32,
    pub height: u32,
}

/// Transform feedback capture: per item the vertex shader varying offset
/// (`None`: `gl_Position`) and slot count.
pub struct TfSpec {
    pub items: Vec<(Option<u32>, u32)>,
}

pub struct DrawRequest<'a> {
    pub program: &'a Program,
    pub buffers: &'a HashMap<u32, Buffer>,
    pub state: &'a GlState,
    pub vao: &'a VertexArray,
    pub samplers: &'a [Option<Sampler<'a>>],
    pub scale_x: f32,
    pub scale_y: f32,
    /// WebGL 2: the maximum index value restarts strips and fans.
    pub restart: bool,
    /// Shade fragments in 2×2 quads (derivatives, mipmapped textures).
    pub quads: bool,
    pub tf: Option<&'a TfSpec>,
}

pub struct DrawCall {
    pub mode: u32,
    pub first: i32,
    pub count: i32,
    /// Index type and byte offset.
    pub elements: Option<(u32, u64)>,
    pub instances: u32,
    /// `gl_DrawID` of a multi-draw.
    pub draw_id: i32,
}

#[derive(Default)]
pub struct DrawResult {
    /// Fragments that passed every test (occlusion queries).
    pub samples: u64,
    /// Captured transform feedback values, interleaved per vertex.
    pub captured: Vec<f32>,
    pub captured_vertices: u64,
}

#[derive(Clone)]
struct VertexOut {
    clip: [f32; 4],
    point_size: f32,
    vary: Vec<f32>,
}

/// A bound attribute buffer: its bytes, layout and divisor.
type AttribSource<'a> = (&'a [u8], AttribPointer, u32);

/// Vertex shading inputs shared by every vertex of a draw.
struct VertexFetch<'a> {
    /// Per program attribute: per column location, the bound buffer or the
    /// generic value.
    attrs: Vec<(usize, Option<AttribSource<'a>>)>,
}

fn read_attrib(data: &[u8], ptr: &AttribPointer, vertex: usize) -> [f32; 4] {
    let comps = ptr.size.clamp(1, 4) as usize;
    let size = match ptr.ty {
        g_ty::FLOAT | g_ty::INT | g_ty::UNSIGNED_INT | g_ty::FIXED => 4,
        g_ty::SHORT | g_ty::UNSIGNED_SHORT | g_ty::HALF_FLOAT => 2,
        g_ty::INT_2_10_10_10_REV | g_ty::UNSIGNED_INT_2_10_10_10_REV => 4,
        _ => 1,
    };
    let packed = matches!(
        ptr.ty,
        g_ty::INT_2_10_10_10_REV | g_ty::UNSIGNED_INT_2_10_10_10_REV
    );
    let elem = if packed { 4 } else { size * comps };
    let stride = if ptr.stride > 0 {
        ptr.stride as usize
    } else {
        elem
    };
    let base = vertex * stride + ptr.offset.max(0) as usize;
    let mut out = [0.0f32, 0.0, 0.0, 1.0];
    if packed {
        let Some(raw) = data.get(base..base + 4) else {
            return out;
        };
        let v = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let parts = [v & 1023, (v >> 10) & 1023, (v >> 20) & 1023, v >> 30];
        for (k, slot) in out.iter_mut().enumerate().take(comps) {
            let bits = if k == 3 { 2 } else { 10 };
            let raw = parts[k];
            *slot = if ptr.ty == g_ty::INT_2_10_10_10_REV {
                let signed = ((raw << (32 - bits)) as i32) >> (32 - bits);
                let max = ((1 << (bits - 1)) - 1) as f32;
                if ptr.normalized {
                    (signed as f32 / max).max(-1.0)
                } else {
                    signed as f32
                }
            } else {
                let max = ((1u32 << bits) - 1) as f32;
                if ptr.normalized {
                    raw as f32 / max
                } else {
                    raw as f32
                }
            };
        }
        return out;
    }
    let norm = ptr.normalized && !ptr.integer;
    for (i, slot) in out.iter_mut().take(comps).enumerate() {
        let at = base + i * size;
        let Some(raw) = data.get(at..at + size) else {
            continue;
        };
        *slot = match ptr.ty {
            g_ty::FLOAT => f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
            g_ty::HALF_FLOAT => tex::f16_to_f32(u16::from_le_bytes([raw[0], raw[1]])),
            g_ty::BYTE => {
                let v = f32::from(raw[0] as i8);
                if norm { (v / 127.0).max(-1.0) } else { v }
            }
            g_ty::UNSIGNED_BYTE => {
                let v = f32::from(raw[0]);
                if norm { v / 255.0 } else { v }
            }
            g_ty::SHORT => {
                let v = f32::from(i16::from_le_bytes([raw[0], raw[1]]));
                if norm { (v / 32767.0).max(-1.0) } else { v }
            }
            g_ty::UNSIGNED_SHORT => {
                let v = f32::from(u16::from_le_bytes([raw[0], raw[1]]));
                if norm { v / 65535.0 } else { v }
            }
            g_ty::INT => {
                let v = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                if norm {
                    (v as f64 / f64::from(i32::MAX)).max(-1.0) as f32
                } else {
                    v as f32
                }
            }
            g_ty::UNSIGNED_INT => {
                let v = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                if norm {
                    (f64::from(v) / f64::from(u32::MAX)) as f32
                } else {
                    v as f32
                }
            }
            g_ty::FIXED => i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 / 65536.0,
            _ => 0.0,
        };
    }
    out
}

/// Vertex attribute component types.
mod g_ty {
    pub const BYTE: u32 = 0x1400;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const SHORT: u32 = 0x1402;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const INT: u32 = 0x1404;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const FLOAT: u32 = 0x1406;
    pub const FIXED: u32 = 0x140C;
    pub const HALF_FLOAT: u32 = 0x140B;
    pub const INT_2_10_10_10_REV: u32 = 0x8D9F;
    pub const UNSIGNED_INT_2_10_10_10_REV: u32 = 0x8368;
}

/// Read the index list of an indexed draw (`None`: out of range).
fn read_indices(buffer: &[u8], ty: u32, offset: u64, count: usize) -> Option<Vec<u32>> {
    let size = match ty {
        0x1401 => 1,
        0x1403 => 2,
        0x1405 => 4,
        _ => return None,
    };
    let start = usize::try_from(offset).ok()?;
    let bytes = buffer.get(start..start.checked_add(count.checked_mul(size)?)?)?;
    Some(match size {
        1 => bytes.iter().map(|b| u32::from(*b)).collect(),
        2 => bytes
            .chunks_exact(2)
            .map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])))
            .collect(),
        _ => bytes
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect(),
    })
}

/// Draw `call` into `targets`.
pub fn draw(req: &DrawRequest<'_>, targets: &mut Targets<'_>, call: &DrawCall) -> DrawResult {
    let mut result = DrawResult::default();
    let Some(vs) = req.program.vs.as_ref() else {
        return result;
    };
    if req.program.fs.is_none() || call.count <= 0 || call.count > 16_000_000 || call.instances == 0
    {
        return result;
    }
    let (indices, restart_value) = match call.elements {
        None => (None, None),
        Some((ty, offset)) => {
            let Some(buffer) = req.buffers.get(&req.vao.element_buffer) else {
                return result;
            };
            let Some(list) = read_indices(&buffer.data, ty, offset, call.count as usize) else {
                return result;
            };
            let restart = req.restart.then_some(match ty {
                0x1401 => 0xFF,
                0x1403 => 0xFFFF,
                _ => u32::MAX,
            });
            (Some(list), restart)
        }
    };
    let vertex_count = match &indices {
        Some(list) => list.len(),
        None => call.count as usize,
    };
    // Attributes: resolve each location's buffer once.
    let mut fetch_spec = VertexFetch { attrs: Vec::new() };
    for attr in &req.program.attributes {
        let cols = attr.base.mat_dims().0.max(1);
        for c in 0..cols {
            let loc = attr.location as usize + c;
            if loc >= ATTRIB_SLOTS {
                continue;
            }
            let bound = if req.vao.enabled[loc] {
                req.vao.pointers[loc].and_then(|ptr| {
                    let buffer = req.buffers.get(&ptr.buffer)?;
                    Some((&buffer.data[..], ptr, req.vao.divisors[loc]))
                })
            } else {
                None
            };
            fetch_spec.attrs.push((loc, bound));
        }
    }
    // Indexed draws shade every distinct vertex once (a GPU's post-transform
    // cache): meshes share each vertex between ~6 triangles.
    let mut slots: Vec<u32> = Vec::new();
    let mut fetch: Vec<u32> = Vec::new();
    if let Some(list) = &indices {
        let max = list
            .iter()
            .copied()
            .filter(|v| Some(*v) != restart_value)
            .max()
            .unwrap_or(0) as usize;
        slots.reserve(list.len());
        if max < list.len() * 4 + 4096 {
            let mut remap = vec![u32::MAX; max + 1];
            for &index in list {
                if Some(index) == restart_value {
                    slots.push(u32::MAX);
                    continue;
                }
                let slot = &mut remap[index as usize];
                if *slot == u32::MAX {
                    *slot = fetch.len() as u32;
                    fetch.push(index);
                }
                slots.push(*slot);
            }
        } else {
            let mut remap = HashMap::with_capacity(list.len());
            for &index in list {
                if Some(index) == restart_value {
                    slots.push(u32::MAX);
                    continue;
                }
                let slot = *remap.entry(index).or_insert_with(|| {
                    fetch.push(index);
                    fetch.len() as u32 - 1
                });
                slots.push(slot);
            }
        }
    }
    let indexed = indices.is_some();
    let per_instance = if indexed { fetch.len() } else { vertex_count };
    let instances = call.instances as usize;
    let shade_count = per_instance * instances;
    if shade_count == 0 || shade_count > 32_000_000 {
        return result;
    }
    let first = call.first.max(0) as u32;
    let (program, state, samplers) = (req.program, req.state, req.samplers);
    let fetch_spec = &fetch_spec;
    let fetch = &fetch;
    let shade = |range: std::ops::Range<usize>| -> Vec<VertexOut> {
        let mut vm = Vm::new(
            vs,
            &program.uniform_values,
            &program.vs_uniform_map,
            &vs.consts,
            &program.vs_attrib_map,
            samplers,
        );
        vm.draw_id = call.draw_id;
        let mut out_verts = Vec::with_capacity(range.len());
        for j in range {
            let instance = j / per_instance;
            let k = j % per_instance;
            let index = if indexed { fetch[k] } else { first + k as u32 };
            for (loc, bound) in &fetch_spec.attrs {
                vm.attribs[*loc] = match bound {
                    Some((data, ptr, divisor)) => {
                        let element = if *divisor == 0 {
                            index as usize
                        } else {
                            instance / *divisor as usize
                        };
                        read_attrib(data, ptr, element)
                    }
                    None => state.attrib_values[*loc],
                };
            }
            vm.vertex_id = index as i32;
            vm.instance_id = instance as i32;
            let out = vm.run();
            out_verts.push(VertexOut {
                clip: out.position,
                point_size: out.point_size,
                vary: vm.varyings_out.clone(),
            });
        }
        out_verts
    };
    // Vertex shaders can be long: large batches shade on several threads.
    let threads = if shade_count >= 512 {
        std::thread::available_parallelism()
            .map(|n| n.get().min(8))
            .unwrap_or(1)
    } else {
        1
    };
    let mut vertices: Vec<VertexOut> = if threads <= 1 {
        shade(0..shade_count)
    } else {
        let per = shade_count.div_ceil(threads);
        std::thread::scope(|scope| {
            let parts: Vec<_> = (0..shade_count)
                .step_by(per)
                .map(|start| {
                    let shade = &shade;
                    scope.spawn(move || shade(start..(start + per).min(shade_count)))
                })
                .collect();
            let mut all = Vec::with_capacity(shade_count);
            for part in parts {
                all.extend(
                    part.join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                );
            }
            all
        })
    };
    // Primitive assembly: segments split at restart indices.
    let mut segments: Vec<std::ops::Range<usize>> = Vec::new();
    {
        let mut start = 0;
        #[allow(clippy::needless_range_loop)] // `slots` is empty when not indexed
        for i in 0..vertex_count {
            if indexed && slots[i] == u32::MAX {
                segments.push(start..i);
                start = i + 1;
            }
        }
        segments.push(start..vertex_count);
    }
    let mut tris: Vec<[usize; 3]> = Vec::new();
    let mut lines: Vec<[usize; 2]> = Vec::new();
    let mut points: Vec<usize> = Vec::new();
    for inst in 0..instances {
        let base = inst * per_instance;
        let at = |i: usize| base + if indexed { slots[i] as usize } else { i };
        for seg in &segments {
            let n = seg.len();
            let s = seg.start;
            match call.mode {
                g::TRIANGLES => {
                    let mut i = 0;
                    while i + 2 < n {
                        tris.push([at(s + i), at(s + i + 1), at(s + i + 2)]);
                        i += 3;
                    }
                }
                g::TRIANGLE_STRIP => {
                    for i in 0..n.saturating_sub(2) {
                        if i % 2 == 0 {
                            tris.push([at(s + i), at(s + i + 1), at(s + i + 2)]);
                        } else {
                            tris.push([at(s + i + 1), at(s + i), at(s + i + 2)]);
                        }
                    }
                }
                g::TRIANGLE_FAN => {
                    for i in 1..n.saturating_sub(1) {
                        tris.push([at(s), at(s + i), at(s + i + 1)]);
                    }
                }
                g::LINES => {
                    let mut i = 0;
                    while i + 1 < n {
                        lines.push([at(s + i), at(s + i + 1)]);
                        i += 2;
                    }
                }
                g::LINE_STRIP | g::LINE_LOOP => {
                    for i in 0..n.saturating_sub(1) {
                        lines.push([at(s + i), at(s + i + 1)]);
                    }
                    if call.mode == g::LINE_LOOP && n > 2 {
                        lines.push([at(s + n - 1), at(s)]);
                    }
                }
                g::POINTS => points.extend((0..n).map(|i| at(s + i))),
                _ => {}
            }
        }
    }
    if let Some(tf) = req.tf {
        let order: Vec<usize> = if !tris.is_empty() {
            tris.iter().flatten().copied().collect()
        } else if !lines.is_empty() {
            lines.iter().flatten().copied().collect()
        } else {
            points.clone()
        };
        for v in order {
            let vert = &vertices[v];
            for (off, n) in &tf.items {
                match off {
                    None => result.captured.extend_from_slice(&vert.clip),
                    Some(off) => {
                        for k in 0..*n as usize {
                            result
                                .captured
                                .push(vert.vary.get(*off as usize + k).copied().unwrap_or(0.0));
                        }
                    }
                }
            }
            result.captured_vertices += 1;
        }
    }
    if state.rasterizer_discard {
        return result;
    }
    let ctx = FragCtx::new(req, targets.width, targets.height);
    // Clip and set up triangles.
    let mut geoms: Vec<TriGeom> = Vec::new();
    for tri in &tris {
        clip_triangle(&ctx, &mut vertices, *tri, &mut geoms);
    }
    if !geoms.is_empty() {
        result.samples += shade_triangles(&ctx, targets, &vertices, &geoms);
    }
    if !lines.is_empty() || !points.is_empty() {
        let mut band = Band::whole(targets);
        let mut shader = FragShader::new(&ctx);
        for l in &lines {
            result.samples += line(&ctx, &mut band, &mut shader, &vertices, l[0], l[1]);
        }
        for p in &points {
            result.samples += point(&ctx, &mut band, &mut shader, &vertices, *p);
        }
    }
    result
}

struct FragCtx<'a> {
    program: &'a Program,
    state: &'a GlState,
    samplers: &'a [Option<Sampler<'a>>],
    width: u32,
    height: u32,
    scale_x: f32,
    scale_y: f32,
    quads: bool,
    /// Depth/stencil tests can run before the fragment shader.
    early: bool,
    discards: bool,
    /// Varying links that interpolate (the rest are flat).
    smooth: Vec<(usize, usize)>,
    flat: Vec<(usize, usize)>,
}

impl<'a> FragCtx<'a> {
    fn new(req: &DrawRequest<'a>, width: u32, height: u32) -> FragCtx<'a> {
        let fs = req.program.fs.as_ref().expect("linked program");
        let mut smooth = Vec::new();
        let mut flat = Vec::new();
        for link in &req.program.varying_links {
            for k in 0..link.slots as usize {
                let pair = (link.vs_off as usize + k, link.fs_off as usize + k);
                if link.flat {
                    flat.push(pair);
                } else {
                    smooth.push(pair);
                }
            }
        }
        FragCtx {
            program: req.program,
            state: req.state,
            samplers: req.samplers,
            width,
            height,
            scale_x: req.scale_x,
            scale_y: req.scale_y,
            quads: req.quads,
            early: !fs.writes_frag_depth,
            discards: fs.has_discard,
            smooth,
            flat,
        }
    }

    /// The pixel rectangle fragments may touch (viewport ∩ scissor ∩
    /// target), inclusive.
    fn bounds(&self) -> (i32, i32, i32, i32) {
        let v = &self.state.viewport;
        let mut x0 = (v[0] as f32 * self.scale_x).floor() as i32;
        let mut y0 = (v[1] as f32 * self.scale_y).floor() as i32;
        let mut x1 = ((v[0] + v[2]) as f32 * self.scale_x).ceil() as i32 - 1;
        let mut y1 = ((v[1] + v[3]) as f32 * self.scale_y).ceil() as i32 - 1;
        if self.state.scissor_test {
            let s = &self.state.scissor;
            x0 = x0.max((s[0] as f32 * self.scale_x).floor() as i32);
            y0 = y0.max((s[1] as f32 * self.scale_y).floor() as i32);
            x1 = x1.min(((s[0] + s[2]) as f32 * self.scale_x).ceil() as i32 - 1);
            y1 = y1.min(((s[1] + s[3]) as f32 * self.scale_y).ceil() as i32 - 1);
        }
        (
            x0.max(0),
            y0.max(0),
            x1.min(self.width as i32 - 1),
            y1.min(self.height as i32 - 1),
        )
    }

    /// Clip-space position → window pixels (internal resolution), window
    /// depth and 1/w.
    fn project(&self, clip: [f32; 4]) -> Option<([f32; 2], f32, f32)> {
        let w = clip[3];
        if w.abs() <= 1e-20 || !w.is_finite() {
            return None;
        }
        let v = &self.state.viewport;
        let x = (v[0] as f32 + (clip[0] / w + 1.0) * 0.5 * v[2] as f32) * self.scale_x;
        let y = (v[1] as f32 + (clip[1] / w + 1.0) * 0.5 * v[3] as f32) * self.scale_y;
        let [n, f] = self.state.depth_range;
        let z = n + (f - n) * (clip[2] / w + 1.0) * 0.5;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        Some(([x, y], z, 1.0 / w))
    }
}

const SUBPIXEL: f32 = 256.0;
/// Guard band in normalized device coordinates: geometry beyond it is
/// clipped so fixed-point coordinates stay small.
const GUARD: f32 = 8.0;

#[derive(Clone, Copy)]
struct TriGeom {
    /// Fixed-point window positions (×256), CCW (positive area).
    p: [[i64; 2]; 3],
    area: i64,
    /// Top-left-rule ownership of each edge (pixels exactly on it).
    owns: [bool; 3],
    z: [f32; 3],
    iw: [f32; 3],
    front: bool,
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    /// Vertex indices (into the draw's vertex list), in CCW order.
    v: [usize; 3],
    /// Flat varyings come from this vertex.
    provoking: usize,
    offset: f32,
}

/// Clip a triangle against the near/far planes and the guard band, then
/// set up the resulting triangles.
fn clip_triangle(
    ctx: &FragCtx<'_>,
    verts: &mut Vec<VertexOut>,
    tri: [usize; 3],
    out: &mut Vec<TriGeom>,
) {
    let provoking = tri[2];
    // Per plane: distance = a·clip (inside when >= 0).
    let planes: [[f32; 4]; 6] = [
        [0.0, 0.0, 1.0, 1.0],
        [0.0, 0.0, -1.0, 1.0],
        [1.0, 0.0, 0.0, GUARD],
        [-1.0, 0.0, 0.0, GUARD],
        [0.0, 1.0, 0.0, GUARD],
        [0.0, -1.0, 0.0, GUARD],
    ];
    let dist = |p: &[f32; 4], c: &[f32; 4]| p[0] * c[0] + p[1] * c[1] + p[2] * c[2] + p[3] * c[3];
    let mut mask = 0u32;
    for (i, p) in planes.iter().enumerate() {
        let outside = tri
            .iter()
            .filter(|&&v| {
                let d = dist(p, &verts[v].clip);
                d < 0.0 || d.is_nan()
            })
            .count();
        if outside == 3 {
            return;
        }
        if outside > 0 {
            mask |= 1 << i;
        }
    }
    if mask == 0 {
        if let Some(geom) = triangle_geom(ctx, verts, tri, provoking) {
            out.push(geom);
        }
        return;
    }
    let mut poly: Vec<usize> = tri.to_vec();
    for (i, p) in planes.iter().enumerate() {
        if mask & (1 << i) == 0 || poly.len() < 3 {
            continue;
        }
        let mut next = Vec::with_capacity(poly.len() + 2);
        for k in 0..poly.len() {
            let a = poly[k];
            let b = poly[(k + 1) % poly.len()];
            let da = dist(p, &verts[a].clip);
            let db = dist(p, &verts[b].clip);
            let a_in = da >= 0.0;
            let b_in = db >= 0.0;
            if a_in {
                next.push(a);
            }
            if a_in != b_in {
                let t = da / (da - db);
                let (va, vb) = (&verts[a], &verts[b]);
                let clip: [f32; 4] =
                    std::array::from_fn(|c| va.clip[c] + (vb.clip[c] - va.clip[c]) * t);
                let vary = va
                    .vary
                    .iter()
                    .zip(&vb.vary)
                    .map(|(x, y)| x + (y - x) * t)
                    .collect();
                let point_size = va.point_size;
                verts.push(VertexOut {
                    clip,
                    point_size,
                    vary,
                });
                next.push(verts.len() - 1);
            }
        }
        poly = next;
    }
    for k in 1..poly.len().saturating_sub(1) {
        if let Some(geom) = triangle_geom(ctx, verts, [poly[0], poly[k], poly[k + 1]], provoking) {
            out.push(geom);
        }
    }
}

fn edge_fx(a: [i64; 2], b: [i64; 2], p: [i64; 2]) -> i64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// Set up triangle `v` (culling, orientation, bounds); `None` when nothing
/// of it is drawn.
fn triangle_geom(
    ctx: &FragCtx<'_>,
    verts: &[VertexOut],
    v: [usize; 3],
    provoking: usize,
) -> Option<TriGeom> {
    let pa = ctx.project(verts[v[0]].clip)?;
    let pb = ctx.project(verts[v[1]].clip)?;
    let pc = ctx.project(verts[v[2]].clip)?;
    let fx = |p: [f32; 2]| {
        [
            (p[0] * SUBPIXEL).round() as i64,
            (p[1] * SUBPIXEL).round() as i64,
        ]
    };
    let mut p = [fx(pa.0), fx(pb.0), fx(pc.0)];
    let mut z = [pa.1, pb.1, pc.1];
    let mut iw = [pa.2, pb.2, pc.2];
    let mut v = v;
    let area = edge_fx(p[0], p[1], p[2]);
    if area == 0 {
        return None;
    }
    // y points up: counter-clockwise = positive area.
    let ccw = area > 0;
    let front = ccw == (ctx.state.front_face == g::CCW);
    if ctx.state.cull_face
        && match ctx.state.cull_mode {
            g::BACK => !front,
            g::FRONT => front,
            _ => true,
        }
    {
        return None;
    }
    if !ccw {
        p.swap(1, 2);
        z.swap(1, 2);
        iw.swap(1, 2);
        v.swap(1, 2);
    }
    let area = area.abs();
    // Edge i is opposite vertex i: (p1,p2), (p2,p0), (p0,p1).
    let owns = [(1, 2), (2, 0), (0, 1)].map(|(a, b): (usize, usize)| {
        let d = [p[b][0] - p[a][0], p[b][1] - p[a][1]];
        // Left edges (going down) and top edges (horizontal, going left).
        d[1] < 0 || (d[1] == 0 && d[0] < 0)
    });
    let (bx0, by0, bx1, by1) = ctx.bounds();
    let min_x = ((p.iter().map(|q| q[0]).min()? as f32 / SUBPIXEL).floor() as i32).max(bx0);
    let max_x = ((p.iter().map(|q| q[0]).max()? as f32 / SUBPIXEL).ceil() as i32).min(bx1);
    let min_y = ((p.iter().map(|q| q[1]).min()? as f32 / SUBPIXEL).floor() as i32).max(by0);
    let max_y = ((p.iter().map(|q| q[1]).max()? as f32 / SUBPIXEL).ceil() as i32).min(by1);
    if max_x < min_x || max_y < min_y {
        return None;
    }
    // Polygon offset: factor × max depth slope + units × 2⁻²⁴.
    let offset = if ctx.state.polygon_offset_fill {
        let (x0, y0) = (p[0][0] as f32 / SUBPIXEL, p[0][1] as f32 / SUBPIXEL);
        let (x1, y1) = (p[1][0] as f32 / SUBPIXEL, p[1][1] as f32 / SUBPIXEL);
        let (x2, y2) = (p[2][0] as f32 / SUBPIXEL, p[2][1] as f32 / SUBPIXEL);
        let det = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
        let (dzdx, dzdy) = if det != 0.0 {
            (
                ((z[1] - z[0]) * (y2 - y0) - (z[2] - z[0]) * (y1 - y0)) / det,
                ((z[2] - z[0]) * (x1 - x0) - (z[1] - z[0]) * (x2 - x0)) / det,
            )
        } else {
            (0.0, 0.0)
        };
        let [factor, units] = ctx.state.polygon_offset;
        factor * dzdx.abs().max(dzdy.abs()) + units / 16_777_216.0
    } else {
        0.0
    };
    Some(TriGeom {
        p,
        area,
        owns,
        z,
        iw,
        front,
        min_x,
        max_x,
        min_y,
        max_y,
        v,
        provoking,
        offset,
    })
}

/// Shade `tris` in order. Draws covering many pixels split the rows into
/// bands, one thread (and one fragment shader) per band walking every
/// triangle, so per-pixel order (depth, blending) is the submission order.
fn shade_triangles(
    ctx: &FragCtx<'_>,
    targets: &mut Targets<'_>,
    verts: &[VertexOut],
    tris: &[TriGeom],
) -> u64 {
    let Some(mut min_y) = tris.iter().map(|t| t.min_y).min() else {
        return 0;
    };
    let max_y = tris.iter().map(|t| t.max_y).max().unwrap_or(min_y);
    if ctx.quads {
        min_y &= !1;
    }
    let pixels: i64 = tris
        .iter()
        .map(|t| (t.max_y - t.min_y + 1) as i64 * (t.max_x - t.min_x + 1) as i64 / 2)
        .sum();
    let rows = (max_y - min_y + 1) as usize;
    let threads = if pixels >= 12_000 {
        std::thread::available_parallelism()
            .map(|n| n.get().min(8))
            .unwrap_or(1)
            .min(rows)
    } else {
        1
    };
    let shade_band = |mut band: Band<'_>| -> u64 {
        let mut shader = FragShader::new(ctx);
        let mut samples = 0;
        let last_row = band.first_row + band.rows - 1;
        for geom in tris {
            let (r0, r1) = (geom.min_y.max(band.first_row), geom.max_y.min(last_row));
            if r0 <= r1 {
                samples += shader.triangle(ctx, &mut band, verts, geom, r0, r1);
            }
        }
        samples
    };
    let mut per = rows.div_ceil(threads.max(1));
    if ctx.quads {
        per = per.div_ceil(2) * 2;
    }
    let bands = Band::split(targets, min_y, max_y, per);
    if bands.len() <= 1 {
        return bands.into_iter().map(shade_band).sum();
    }
    std::thread::scope(|scope| {
        let shade_band = &shade_band;
        let handles: Vec<_> = bands
            .into_iter()
            .map(|band| scope.spawn(move || shade_band(band)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
            .sum()
    })
}

/// Rows `first_row..first_row + rows` of every target.
struct Band<'a> {
    colors: Vec<Option<(TargetData<'a>, Format)>>,
    depth: Option<&'a mut [f32]>,
    stencil: Option<&'a mut [u8]>,
    first_row: i32,
    rows: i32,
    width: usize,
}

fn split_rows<'a, T>(
    slice: &'a mut [T],
    row_len: usize,
    from: usize,
    ranges: &[usize],
) -> Vec<&'a mut [T]> {
    let mut out = Vec::with_capacity(ranges.len());
    let start = (from * row_len).min(slice.len());
    let mut rest = &mut slice[start..];
    for &rows in ranges {
        let n = (rows * row_len).min(rest.len());
        let (head, tail) = rest.split_at_mut(n);
        out.push(head);
        rest = tail;
    }
    out
}

impl<'a> Band<'a> {
    fn whole<'b>(targets: &'b mut Targets<'a>) -> Band<'b> {
        let height = targets.height as i32;
        Band::split(targets, 0, height - 1, height.max(1) as usize)
            .pop()
            .expect("one band")
    }

    fn split<'b>(
        targets: &'b mut Targets<'a>,
        min_y: i32,
        max_y: i32,
        per: usize,
    ) -> Vec<Band<'b>> {
        let width = targets.width as usize;
        let min_y = min_y.max(0);
        let max_y = max_y.min(targets.height as i32 - 1);
        if max_y < min_y {
            return Vec::new();
        }
        let mut ranges = Vec::new();
        let mut row = min_y;
        while row <= max_y {
            let take = (per as i32).min(max_y - row + 1);
            ranges.push(take as usize);
            row += take;
        }
        let mut colors: Vec<Vec<Option<(TargetData<'b>, Format)>>> =
            (0..ranges.len()).map(|_| Vec::new()).collect();
        for target in targets.colors.iter_mut() {
            match target {
                Some(t) => {
                    let c = t.format.channels as usize;
                    let fmt = t.format;
                    let parts: Vec<TargetData<'b>> = match &mut t.data {
                        TargetData::U8(d) => split_rows(d, width * c, min_y as usize, &ranges)
                            .into_iter()
                            .map(TargetData::U8)
                            .collect(),
                        TargetData::F32(d) => split_rows(d, width * c, min_y as usize, &ranges)
                            .into_iter()
                            .map(TargetData::F32)
                            .collect(),
                    };
                    for (i, part) in parts.into_iter().enumerate() {
                        colors[i].push(Some((part, fmt)));
                    }
                }
                None => {
                    for c in colors.iter_mut() {
                        c.push(None);
                    }
                }
            }
        }
        let mut depths: Vec<Option<&'b mut [f32]>> = match targets.depth.as_deref_mut() {
            Some(d) => split_rows(d, width, min_y as usize, &ranges)
                .into_iter()
                .map(Some)
                .collect(),
            None => (0..ranges.len()).map(|_| None).collect(),
        };
        let mut stencils: Vec<Option<&'b mut [u8]>> = match targets.stencil.as_deref_mut() {
            Some(s) => split_rows(s, width, min_y as usize, &ranges)
                .into_iter()
                .map(Some)
                .collect(),
            None => (0..ranges.len()).map(|_| None).collect(),
        };
        let mut bands = Vec::with_capacity(ranges.len());
        let mut row = min_y;
        for (i, colors) in colors.into_iter().enumerate() {
            bands.push(Band {
                colors,
                depth: depths[i].take(),
                stencil: stencils[i].take(),
                first_row: row,
                rows: ranges[i] as i32,
                width,
            });
            row += ranges[i] as i32;
        }
        bands
    }

    fn contains_row(&self, y: i32) -> bool {
        y >= self.first_row && y < self.first_row + self.rows
    }

    fn index(&self, x: i32, y: i32) -> usize {
        (y - self.first_row) as usize * self.width + x as usize
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Test {
    Pass,
    StencilFail,
    DepthFail,
}

fn stencil_compare(func: u32, reference: u32, value: u32) -> bool {
    match func {
        g::NEVER => false,
        g::LESS => reference < value,
        g::LEQUAL => reference <= value,
        g::GREATER => reference > value,
        g::GEQUAL => reference >= value,
        g::EQUAL => reference == value,
        g::NOTEQUAL => reference != value,
        _ => true,
    }
}

fn depth_compare(func: u32, value: f32, existing: f32) -> bool {
    match func {
        g::NEVER => false,
        g::LESS => value < existing,
        g::EQUAL => value == existing,
        g::LEQUAL => value <= existing,
        g::GREATER => value > existing,
        g::NOTEQUAL => value != existing,
        g::GEQUAL => value >= existing,
        _ => true,
    }
}

fn face_state(state: &GlState, front: bool) -> &StencilFace {
    &state.stencil[usize::from(!front)]
}

fn depth_stencil_test(state: &GlState, band: &Band<'_>, i: usize, depth: f32, front: bool) -> Test {
    if state.stencil_test
        && let Some(s) = band.stencil.as_deref()
    {
        let face = face_state(state, front);
        let value = u32::from(s.get(i).copied().unwrap_or(0));
        let reference = face.reference.clamp(0, 255) as u32;
        if !stencil_compare(
            face.func,
            reference & face.value_mask,
            value & face.value_mask,
        ) {
            return Test::StencilFail;
        }
    }
    if state.depth_test
        && let Some(d) = band.depth.as_deref()
        && !depth_compare(state.depth_func, depth, d.get(i).copied().unwrap_or(1.0))
    {
        return Test::DepthFail;
    }
    Test::Pass
}

fn stencil_op_of(face: &StencilFace, test: Test) -> u32 {
    match test {
        Test::StencilFail => face.fail,
        Test::DepthFail => face.zfail,
        Test::Pass => face.zpass,
    }
}

fn apply_stencil(state: &GlState, band: &mut Band<'_>, i: usize, front: bool, test: Test) {
    if !state.stencil_test {
        return;
    }
    let Some(s) = band.stencil.as_deref_mut() else {
        return;
    };
    let face = face_state(state, front);
    let op = stencil_op_of(face, test);
    if op == g::KEEP {
        return;
    }
    let Some(slot) = s.get_mut(i) else {
        return;
    };
    let old = *slot;
    let reference = face.reference.clamp(0, 255) as u8;
    let new = match op {
        g::ZERO => 0,
        g::REPLACE => reference,
        g::INCR => old.saturating_add(1),
        g::DECR => old.saturating_sub(1),
        g::INVERT => !old,
        g::INCR_WRAP => old.wrapping_add(1),
        g::DECR_WRAP => old.wrapping_sub(1),
        _ => old,
    };
    let mask = face.write_mask as u8;
    *slot = (old & !mask) | (new & mask);
}

/// Whether a failing test changes the stencil buffer (then a discarding
/// shader must run first to know whether the fragment survives).
fn fail_writes_stencil(state: &GlState, front: bool, test: Test) -> bool {
    state.stencil_test && stencil_op_of(face_state(state, front), test) != g::KEEP
}

/// Write the fragment outputs of `vm` at band index `i`.
fn write_colors(state: &GlState, band: &mut Band<'_>, i: usize, vm: &Vm<'_>) {
    for (loc, target) in band.colors.iter_mut().enumerate() {
        let Some((data, format)) = target else {
            continue;
        };
        let Some(src) = vm.frag_color(loc as u32) else {
            continue;
        };
        write_color(state, data, *format, i, src);
    }
}

fn write_color(
    state: &GlState,
    data: &mut TargetData<'_>,
    format: Format,
    i: usize,
    src: [f32; 4],
) {
    let c = format.channels as usize;
    let mask = state.color_mask;
    let blend = state.blend && !format.is_integer();
    match data {
        TargetData::U8(bytes) => {
            let Some(px) = bytes.get_mut(i * c..i * c + c) else {
                return;
            };
            let srgb = format.srgb;
            let mut s = src;
            for v in &mut s {
                *v = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
            }
            let out = if blend {
                let mut dst = [0.0, 0.0, 0.0, 1.0];
                if srgb {
                    let lut = tex::srgb_lut();
                    for k in 0..c.min(3) {
                        dst[k] = lut[px[k] as usize];
                    }
                    if c == 4 {
                        dst[3] = f32::from(px[3]) / 255.0;
                    }
                } else {
                    for k in 0..c {
                        dst[k] = f32::from(px[k]) / 255.0;
                    }
                }
                let mut o = blend_colors(state, s, dst);
                for v in &mut o {
                    *v = v.clamp(0.0, 1.0);
                }
                o
            } else {
                s
            };
            for k in 0..c {
                if mask[k] {
                    let v = if srgb && k < 3 {
                        tex::linear_to_srgb(out[k])
                    } else {
                        out[k]
                    };
                    px[k] = quantize(format, k, v);
                }
            }
        }
        TargetData::F32(values) => {
            let Some(px) = values.get_mut(i * c..i * c + c) else {
                return;
            };
            let out = if blend {
                let mut dst = [0.0, 0.0, 0.0, 1.0];
                dst[..c].copy_from_slice(px);
                blend_colors(state, src, dst)
            } else {
                src
            };
            for k in 0..c {
                if mask[k] {
                    px[k] = match format.kind {
                        Kind::Int | Kind::UInt => out[k].trunc(),
                        Kind::Unorm => out[k].clamp(0.0, 1.0),
                        Kind::Snorm => out[k].clamp(-1.0, 1.0),
                        _ => out[k],
                    };
                }
            }
        }
    }
}

#[inline]
fn quantize(format: Format, k: usize, v: f32) -> u8 {
    let bits = format.bits[k.min(3)];
    if bits > 0 && bits < 8 {
        let max = ((1u32 << bits) - 1) as f32;
        (((v * max).round() / max) * 255.0).round() as u8
    } else {
        (v * 255.0).round() as u8
    }
}

fn blend_colors(state: &GlState, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    let k = state.blend_color;
    let sf = blend_factor(state.blend_src_rgb, src, dst, k);
    let df = blend_factor(state.blend_dst_rgb, src, dst, k);
    let sa = blend_factor(state.blend_src_alpha, src, dst, k);
    let da = blend_factor(state.blend_dst_alpha, src, dst, k);
    let mut out = [0.0f32; 4];
    for i in 0..3 {
        out[i] = equation(
            state.blend_eq_rgb,
            src[i],
            dst[i],
            src[i] * sf[i],
            dst[i] * df[i],
        );
    }
    out[3] = equation(
        state.blend_eq_alpha,
        src[3],
        dst[3],
        src[3] * sa[3],
        dst[3] * da[3],
    );
    out
}

fn equation(eq: u32, src: f32, dst: f32, s: f32, d: f32) -> f32 {
    match eq {
        g::FUNC_SUBTRACT => s - d,
        g::FUNC_REVERSE_SUBTRACT => d - s,
        // MIN/MAX ignore the factors.
        g::MIN => src.min(dst),
        g::MAX => src.max(dst),
        _ => s + d,
    }
}

fn blend_factor(factor: u32, src: [f32; 4], dst: [f32; 4], k: [f32; 4]) -> [f32; 4] {
    match factor {
        g::ZERO => [0.0; 4],
        g::ONE => [1.0; 4],
        g::SRC_COLOR => src,
        g::ONE_MINUS_SRC_COLOR => src.map(|v| 1.0 - v),
        g::SRC_ALPHA => [src[3]; 4],
        g::ONE_MINUS_SRC_ALPHA => [1.0 - src[3]; 4],
        g::DST_ALPHA => [dst[3]; 4],
        g::ONE_MINUS_DST_ALPHA => [1.0 - dst[3]; 4],
        g::DST_COLOR => dst,
        g::ONE_MINUS_DST_COLOR => dst.map(|v| 1.0 - v),
        g::CONSTANT_COLOR => k,
        g::ONE_MINUS_CONSTANT_COLOR => k.map(|v| 1.0 - v),
        g::CONSTANT_ALPHA => [k[3]; 4],
        g::ONE_MINUS_CONSTANT_ALPHA => [1.0 - k[3]; 4],
        g::SRC_ALPHA_SATURATE => {
            let sat = src[3].min(1.0 - dst[3]);
            [sat, sat, sat, 1.0]
        }
        _ => [1.0; 4],
    }
}

/// Four fragment VMs (lane 0 alone outside quad mode) reused across the
/// primitives of one band.
struct FragShader<'a> {
    lanes: [Vm<'a>; 4],
    /// Per smooth varying: values at the triangle's three vertices.
    tri_vary: Vec<[f32; 3]>,
}

impl<'a> FragShader<'a> {
    fn new(ctx: &FragCtx<'a>) -> FragShader<'a> {
        let fs = ctx.program.fs.as_ref().expect("linked program");
        let make = || {
            let mut vm = Vm::new(
                fs,
                &ctx.program.uniform_values,
                &ctx.program.fs_uniform_map,
                &fs.consts,
                &[],
                ctx.samplers,
            );
            vm.grad_scale = [ctx.scale_x, ctx.scale_y];
            vm
        };
        FragShader {
            lanes: [make(), make(), make(), make()],
            tri_vary: Vec::new(),
        }
    }

    /// Load flat varyings and the per-vertex smooth values of a triangle.
    fn setup(&mut self, ctx: &FragCtx<'_>, verts: &[VertexOut], geom: &TriGeom) {
        let pv = &verts[geom.provoking].vary;
        for lane in &mut self.lanes {
            for &(vs, fs) in &ctx.flat {
                if let Some(slot) = lane.varyings_in.get_mut(fs) {
                    *slot = pv.get(vs).copied().unwrap_or(0.0);
                }
            }
        }
        let (a, b, c) = (
            &verts[geom.v[0]].vary,
            &verts[geom.v[1]].vary,
            &verts[geom.v[2]].vary,
        );
        self.tri_vary.clear();
        for &(vs, _) in &ctx.smooth {
            self.tri_vary.push([
                a.get(vs).copied().unwrap_or(0.0),
                b.get(vs).copied().unwrap_or(0.0),
                c.get(vs).copied().unwrap_or(0.0),
            ]);
        }
    }

    /// Interpolate smooth varyings into lane `l` with perspective weights.
    fn interpolate(&mut self, ctx: &FragCtx<'_>, l: usize, w: [f32; 3]) {
        let lane = &mut self.lanes[l];
        for (k, &(_, fs)) in ctx.smooth.iter().enumerate() {
            let v = self.tri_vary[k];
            if let Some(slot) = lane.varyings_in.get_mut(fs) {
                *slot = v[0] * w[0] + v[1] * w[1] + v[2] * w[2];
            }
        }
    }

    /// Shade rows `row0..=row1` of `geom` into `band`; returns the number of
    /// fragments written.
    fn triangle(
        &mut self,
        ctx: &FragCtx<'_>,
        band: &mut Band<'_>,
        verts: &[VertexOut],
        geom: &TriGeom,
        row0: i32,
        row1: i32,
    ) -> u64 {
        self.setup(ctx, verts, geom);
        if ctx.quads {
            return self.triangle_quads(ctx, band, geom, row0, row1);
        }
        let mut samples = 0;
        for row in row0..=row1 {
            for x in geom.min_x..=geom.max_x {
                let Some((bary, persp, iw)) = coverage(geom, x, row) else {
                    continue;
                };
                let depth = frag_depth(geom, bary);
                samples += self.fragment(ctx, band, geom, x, row, 0, bary, persp, iw, depth, true);
            }
        }
        samples
    }

    fn triangle_quads(
        &mut self,
        ctx: &FragCtx<'_>,
        band: &mut Band<'_>,
        geom: &TriGeom,
        row0: i32,
        row1: i32,
    ) -> u64 {
        let mut samples = 0;
        let (bx0, by0, bx1, by1) = ctx.bounds();
        let mut qy = row0 & !1;
        while qy <= row1 {
            let mut qx = geom.min_x & !1;
            while qx <= geom.max_x {
                let mut live = [false; 4];
                let mut info = [None; 4];
                for l in 0..4 {
                    let (x, y) = (qx + (l as i32 & 1), qy + (l as i32 >> 1));
                    let inside = x >= geom.min_x
                        && x <= geom.max_x
                        && y >= row0
                        && y <= row1
                        && x >= bx0
                        && x <= bx1
                        && y >= by0
                        && y <= by1
                        && band.contains_row(y);
                    if inside && let Some(c) = coverage(geom, x, y) {
                        info[l] = Some(c);
                        live[l] = true;
                    }
                }
                if !live.iter().any(|v| *v) {
                    qx += 2;
                    continue;
                }
                // Early tests decide which covered lanes still matter.
                let mut early_done = [false; 4];
                if ctx.early {
                    for l in 0..4 {
                        let Some((bary, _, _)) = info[l] else {
                            continue;
                        };
                        let (x, y) = (qx + (l as i32 & 1), qy + (l as i32 >> 1));
                        let i = band.index(x, y);
                        let depth = frag_depth(geom, bary);
                        let test = depth_stencil_test(ctx.state, band, i, depth, geom.front);
                        if test != Test::Pass
                            && !(ctx.discards && fail_writes_stencil(ctx.state, geom.front, test))
                        {
                            apply_stencil(ctx.state, band, i, geom.front, test);
                            live[l] = false;
                            early_done[l] = true;
                        }
                    }
                    if !live.iter().any(|v| *v) {
                        qx += 2;
                        continue;
                    }
                }
                // Every lane (helpers too) gets inputs at its pixel centre.
                for (l, lane) in info.iter().enumerate() {
                    let (x, y) = (qx + (l as i32 & 1), qy + (l as i32 >> 1));
                    let (bary, persp, iw) = lane.unwrap_or_else(|| extrapolate(geom, x, y));
                    let depth = frag_depth(geom, bary);
                    self.interpolate(ctx, l, persp);
                    self.lanes[l].frag = frag_inputs(ctx, x, y, depth, iw, geom.front);
                }
                run_quad(&mut self.lanes);
                for l in 0..4 {
                    if !live[l] || early_done[l] {
                        continue;
                    }
                    let Some((bary, _, _)) = info[l] else {
                        continue;
                    };
                    let (x, y) = (qx + (l as i32 & 1), qy + (l as i32 >> 1));
                    let depth = frag_depth(geom, bary);
                    samples += self.finish(ctx, band, geom.front, x, y, l, depth);
                }
                qx += 2;
            }
            qy += 2;
        }
        samples
    }

    /// Test, shade and write one fragment with lane `l` (single-lane mode).
    #[allow(clippy::too_many_arguments)]
    fn fragment(
        &mut self,
        ctx: &FragCtx<'_>,
        band: &mut Band<'_>,
        geom: &TriGeom,
        x: i32,
        y: i32,
        l: usize,
        _bary: [f32; 3],
        persp: [f32; 3],
        iw: f32,
        depth: f32,
        front: bool,
    ) -> u64 {
        let front = front && geom.front;
        let i = band.index(x, y);
        if ctx.early {
            let test = depth_stencil_test(ctx.state, band, i, depth, front);
            if test != Test::Pass {
                if !(ctx.discards && fail_writes_stencil(ctx.state, front, test)) {
                    apply_stencil(ctx.state, band, i, front, test);
                    return 0;
                }
                self.interpolate(ctx, l, persp);
                self.lanes[l].frag = frag_inputs(ctx, x, y, depth, iw, front);
                self.lanes[l].run();
                if !self.lanes[l].discarded() {
                    apply_stencil(ctx.state, band, i, front, test);
                }
                return 0;
            }
        }
        self.interpolate(ctx, l, persp);
        self.lanes[l].frag = frag_inputs(ctx, x, y, depth, iw, front);
        self.lanes[l].run();
        self.finish(ctx, band, front, x, y, l, depth)
    }

    /// After the shader ran: late tests, colour/depth/stencil writes.
    #[allow(clippy::too_many_arguments)]
    fn finish(
        &mut self,
        ctx: &FragCtx<'_>,
        band: &mut Band<'_>,
        front: bool,
        x: i32,
        y: i32,
        l: usize,
        depth: f32,
    ) -> u64 {
        let vm = &self.lanes[l];
        if vm.discarded() {
            return 0;
        }
        let i = band.index(x, y);
        let depth = match vm.frag_depth() {
            Some(d) => d.clamp(0.0, 1.0),
            None => depth,
        };
        let test = depth_stencil_test(ctx.state, band, i, depth, front);
        apply_stencil(ctx.state, band, i, front, test);
        if test != Test::Pass {
            return 0;
        }
        write_colors(ctx.state, band, i, vm);
        if ctx.state.depth_test
            && ctx.state.depth_mask
            && let Some(d) = band.depth.as_deref_mut().and_then(|d| d.get_mut(i))
        {
            *d = depth;
        }
        1
    }
}

fn frag_inputs(ctx: &FragCtx<'_>, x: i32, y: i32, depth: f32, iw: f32, front: bool) -> FragInputs {
    FragInputs {
        coord: [
            (x as f32 + 0.5) / ctx.scale_x,
            (y as f32 + 0.5) / ctx.scale_y,
            depth,
            iw,
        ],
        point_coord: [0.0, 0.0],
        front_facing: front,
    }
}

/// Screen barycentrics, perspective-correct weights and interpolated 1/w
/// of pixel `(x, y)` when the triangle covers its centre.
#[inline]
fn coverage(geom: &TriGeom, x: i32, y: i32) -> Option<([f32; 3], [f32; 3], f32)> {
    let half = (SUBPIXEL / 2.0) as i64;
    let p = [
        x as i64 * SUBPIXEL as i64 + half,
        y as i64 * SUBPIXEL as i64 + half,
    ];
    let e = [
        edge_fx(geom.p[1], geom.p[2], p),
        edge_fx(geom.p[2], geom.p[0], p),
        edge_fx(geom.p[0], geom.p[1], p),
    ];
    for (&ek, &owns) in e.iter().zip(&geom.owns) {
        if ek < 0 || (ek == 0 && !owns) {
            return None;
        }
    }
    Some(weights(geom, e))
}

/// Weights of a pixel outside the triangle (helper lanes).
fn extrapolate(geom: &TriGeom, x: i32, y: i32) -> ([f32; 3], [f32; 3], f32) {
    let half = (SUBPIXEL / 2.0) as i64;
    let p = [
        x as i64 * SUBPIXEL as i64 + half,
        y as i64 * SUBPIXEL as i64 + half,
    ];
    let e = [
        edge_fx(geom.p[1], geom.p[2], p),
        edge_fx(geom.p[2], geom.p[0], p),
        edge_fx(geom.p[0], geom.p[1], p),
    ];
    weights(geom, e)
}

#[inline]
fn weights(geom: &TriGeom, e: [i64; 3]) -> ([f32; 3], [f32; 3], f32) {
    let inv = 1.0 / geom.area as f64;
    let b = [
        (e[0] as f64 * inv) as f32,
        (e[1] as f64 * inv) as f32,
        (e[2] as f64 * inv) as f32,
    ];
    let w = [b[0] * geom.iw[0], b[1] * geom.iw[1], b[2] * geom.iw[2]];
    let sum = w[0] + w[1] + w[2];
    let sum = if sum.abs() < 1e-30 { 1e-30 } else { sum };
    (
        [b[0], b[1], b[2]],
        [w[0] / sum, w[1] / sum, w[2] / sum],
        sum,
    )
}

#[inline]
fn frag_depth(geom: &TriGeom, b: [f32; 3]) -> f32 {
    (b[0] * geom.z[0] + b[1] * geom.z[1] + b[2] * geom.z[2] + geom.offset).clamp(0.0, 1.0)
}

/// Clip a line segment's endpoints against the near/far planes.
fn clip_line(a: &VertexOut, b: &VertexOut) -> Option<(VertexOut, VertexOut)> {
    let mut a = a.clone();
    let mut b = b.clone();
    for sign in [1.0f32, -1.0] {
        let da = sign * a.clip[2] + a.clip[3];
        let db = sign * b.clip[2] + b.clip[3];
        if da < 0.0 && db < 0.0 {
            return None;
        }
        if da < 0.0 || db < 0.0 {
            let t = da / (da - db);
            let lerp = |p: &VertexOut, q: &VertexOut| VertexOut {
                clip: std::array::from_fn(|c| p.clip[c] + (q.clip[c] - p.clip[c]) * t),
                point_size: p.point_size,
                vary: p
                    .vary
                    .iter()
                    .zip(&q.vary)
                    .map(|(x, y)| x + (y - x) * t)
                    .collect(),
            };
            if da < 0.0 {
                a = lerp(&a, &b);
            } else {
                b = lerp(&a, &b);
            }
        }
    }
    Some((a, b))
}

fn line(
    ctx: &FragCtx<'_>,
    band: &mut Band<'_>,
    shader: &mut FragShader<'_>,
    verts: &[VertexOut],
    a: usize,
    b: usize,
) -> u64 {
    let Some((va, vb)) = clip_line(&verts[a], &verts[b]) else {
        return 0;
    };
    let (Some((pa, za, iwa)), Some((pb, zb, iwb))) = (ctx.project(va.clip), ctx.project(vb.clip))
    else {
        return 0;
    };
    let (bx0, by0, bx1, by1) = ctx.bounds();
    let dx = pb[0] - pa[0];
    let dy = pb[1] - pa[1];
    let steps = dx.abs().max(dy.abs()).ceil().clamp(1.0, 65_536.0) as i32;
    // Flat varyings from the second (provoking) vertex.
    for lane in &mut shader.lanes[..1] {
        for &(vs, fs) in &ctx.flat {
            if let Some(slot) = lane.varyings_in.get_mut(fs) {
                *slot = vb.vary.get(vs).copied().unwrap_or(0.0);
            }
        }
    }
    let mut samples = 0;
    for s in 0..steps {
        let t = (s as f32 + 0.5) / steps as f32;
        let px = (pa[0] + dx * t).floor() as i32;
        let py = (pa[1] + dy * t).floor() as i32;
        if px < bx0 || py < by0 || px > bx1 || py > by1 || !band.contains_row(py) {
            continue;
        }
        let depth = (za + (zb - za) * t).clamp(0.0, 1.0);
        let wa = iwa * (1.0 - t);
        let wb = iwb * t;
        let iw = wa + wb;
        if iw.abs() < 1e-30 {
            continue;
        }
        let lane = &mut shader.lanes[0];
        for &(vs, fs) in &ctx.smooth {
            let x = va.vary.get(vs).copied().unwrap_or(0.0);
            let y = vb.vary.get(vs).copied().unwrap_or(0.0);
            if let Some(slot) = lane.varyings_in.get_mut(fs) {
                *slot = (x * wa + y * wb) / iw;
            }
        }
        samples += simple_fragment(ctx, band, shader, px, py, depth, iw, None);
    }
    samples
}

/// A fragment of a line or point (no derivatives, front-facing).
#[allow(clippy::too_many_arguments)]
fn simple_fragment(
    ctx: &FragCtx<'_>,
    band: &mut Band<'_>,
    shader: &mut FragShader<'_>,
    x: i32,
    y: i32,
    depth: f32,
    iw: f32,
    point_coord: Option<[f32; 2]>,
) -> u64 {
    let i = band.index(x, y);
    if ctx.early {
        let test = depth_stencil_test(ctx.state, band, i, depth, true);
        if test != Test::Pass && !(ctx.discards && fail_writes_stencil(ctx.state, true, test)) {
            apply_stencil(ctx.state, band, i, true, test);
            return 0;
        }
    }
    let mut inputs = frag_inputs(ctx, x, y, depth, iw, true);
    if let Some(pc) = point_coord {
        inputs.point_coord = pc;
    }
    shader.lanes[0].frag = inputs;
    shader.lanes[0].run();
    shader.finish(ctx, band, true, x, y, 0, depth)
}

fn point(
    ctx: &FragCtx<'_>,
    band: &mut Band<'_>,
    shader: &mut FragShader<'_>,
    verts: &[VertexOut],
    index: usize,
) -> u64 {
    let v = &verts[index];
    if v.clip[2] < -v.clip[3] || v.clip[2] > v.clip[3] {
        return 0;
    }
    let Some((center, depth, iw)) = ctx.project(v.clip) else {
        return 0;
    };
    let size = (v.point_size * ctx.scale_y).clamp(1.0, 1024.0);
    if !size.is_finite() {
        return 0;
    }
    let half = size * 0.5;
    let left = center[0] - half;
    let bottom = center[1] - half;
    let (bx0, by0, bx1, by1) = ctx.bounds();
    let x0 = (left.round() as i32).max(bx0);
    let y0 = (bottom.round() as i32).max(by0);
    let x1 = ((left + size).round() as i32 - 1).min(bx1);
    let y1 = ((bottom + size).round() as i32 - 1).min(by1);
    if x1 < x0 || y1 < y0 {
        return 0;
    }
    let lane = &mut shader.lanes[0];
    for &(vs, fs) in ctx.smooth.iter().chain(&ctx.flat) {
        if let Some(slot) = lane.varyings_in.get_mut(fs) {
            *slot = v.vary.get(vs).copied().unwrap_or(0.0);
        }
    }
    let mut samples = 0;
    for py in y0..=y1 {
        if !band.contains_row(py) {
            continue;
        }
        for px in x0..=x1 {
            // gl_PointCoord: origin at the top-left of the point.
            let pc = [
                (px as f32 + 0.5 - left) / size,
                1.0 - (py as f32 + 0.5 - bottom) / size,
            ];
            samples += simple_fragment(ctx, band, shader, px, py, depth, iw, Some(pc));
        }
    }
    samples
}
