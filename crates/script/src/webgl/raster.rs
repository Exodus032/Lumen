//! CPU rasterizer: vertex shading (instanced), primitive assembly with
//! primitive restart, near/far and guard-band clipping, perspective-correct
//! fragment interpolation (flat varyings from the provoking vertex),
//! stencil and depth tests, blending into several colour targets, and
//! transform feedback capture.
//!
//! Vertices and fragments run through lane programs ([`super::exec`]) in
//! batches of [`N`]. A batch takes fragments of successive primitives;
//! their results are tested and written in submission order. Draws worth
//! it split into bands of rows shaded by several threads.
//!
//! Render targets are GL-oriented: row 0 is window y = 0 (the bottom). The
//! default framebuffer may render at a reduced internal resolution (see
//! [`super::state::MAX_INTERNAL_PIXELS`]); `scale_x/y` map canvas pixels to
//! internal pixels. Edge functions use 8-bit sub-pixel fixed point, so
//! shared edges are hit exactly once.

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use super::exec::{LaneProgram, Machine};
use super::lanes::{self, Lanes, Mask, N, bits, from_i32};
use super::lower::Input;
use super::state::{
    ATTRIB_SLOTS, AttribPointer, Buffer, GlState, LinkedLanes, Program, StencilFace, VertexArray, g,
};
use super::tex::{self, Format, Kind, Sampler};

mod msaa;

pub use msaa::MAX as MAX_SAMPLES;
use msaa::Samples;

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
    /// Texels per pixel of every plane (see [`tex::Image::samples`]).
    pub samples: u32,
}

/// What transform feedback captures of every vertex.
pub struct TfSpec {
    pub items: Vec<TfItem>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TfItem {
    Position,
    PointSize,
    /// Vertex shader varying slots: offset and count.
    Varying(u32, u32),
}

impl TfItem {
    pub fn slots(self) -> u32 {
        match self {
            TfItem::Position => 4,
            TfItem::PointSize => 1,
            TfItem::Varying(_, n) => n,
        }
    }
}

pub struct DrawRequest<'a> {
    pub program: &'a Program,
    pub buffers: &'a super::state::IdMap<Buffer>,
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

#[derive(Clone)]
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
    /// The draw was refused because it needs too much memory.
    pub out_of_memory: bool,
}

pub(super) fn read_attrib(data: &[u8], ptr: &AttribPointer, vertex: usize) -> [f32; 4] {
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
    if ptr.integer {
        // `vertexAttribIPointer`: integer slots.
        let mut out = [0.0, 0.0, 0.0, from_i32(1)];
        for (slot, raw) in out.iter_mut().take(comps).zip(
            data.get(base..base + elem)
                .unwrap_or_default()
                .chunks_exact(size),
        ) {
            *slot = from_i32(match (ptr.ty, raw) {
                (g_ty::BYTE, [a]) => i32::from(*a as i8),
                (_, [a]) => i32::from(*a),
                (g_ty::SHORT, [a, b]) => i32::from(i16::from_le_bytes([*a, *b])),
                (_, [a, b]) => i32::from(u16::from_le_bytes([*a, *b])),
                (_, [a, b, c, d]) => i32::from_le_bytes([*a, *b, *c, *d]),
                _ => 0,
            });
        }
        return out;
    }
    let mut out = [0.0f32, 0.0, 0.0, 1.0];
    if ptr.ty == g_ty::FLOAT
        && let Some(raw) = data.get(base..base + elem)
    {
        for (slot, raw) in out.iter_mut().zip(raw.chunks_exact(4)) {
            *slot = f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        }
        return out;
    }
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
    let norm = ptr.normalized;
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
pub(super) fn read_indices(buffer: &[u8], ty: u32, offset: u64, count: usize) -> Option<Vec<u32>> {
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

/// The vertices of a draw after shading (clipping appends more).
struct Vertices {
    clip: Vec<[f32; 4]>,
    point_size: Vec<f32>,
    /// `stride` varying values per vertex, in the order of the vertex
    /// program's results.
    vary: Vec<f32>,
    stride: usize,
}

impl Vertices {
    fn truncate(&mut self, n: usize) {
        self.clip.truncate(n);
        self.point_size.truncate(n);
        self.vary.truncate(n * self.stride);
    }

    fn vary(&self, v: usize) -> &[f32] {
        &self.vary[v * self.stride..(v + 1) * self.stride]
    }

    /// Append the vertex `t` of the way from `a` to `b`.
    fn lerp(&mut self, a: usize, b: usize, t: f32) -> usize {
        let (p, q) = (self.clip[a], self.clip[b]);
        self.clip
            .push(std::array::from_fn(|c| p[c] + (q[c] - p[c]) * t));
        self.point_size.push(self.point_size[a]);
        for i in 0..self.stride {
            let (x, y) = (
                self.vary[a * self.stride + i],
                self.vary[b * self.stride + i],
            );
            self.vary.push(x + (y - x) * t);
        }
        self.clip.len() - 1
    }
}

/// Where the vertex program reads one attribute location.
struct AttribFetch<'a> {
    /// Bytes, layout and divisor of the bound buffer (`None`: the generic
    /// value).
    source: Option<(&'a [u8], AttribPointer, u32)>,
    generic: [f32; 4],
    /// Component and register.
    regs: Vec<(usize, u32)>,
}

/// The benchmark's limit on the threads of a draw.
#[cfg(test)]
pub(super) static THREADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(usize::MAX);

pub(super) fn cores() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    let cores =
        *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(16)));
    #[cfg(test)]
    let cores = cores.min(THREADS.load(Relaxed));
    cores
}

impl AttribFetch<'_> {
    /// Set the registers of the first `n` lanes, which hold vertices
    /// `index` of the instances `instance`.
    fn read(&self, index: &[u32; N], instance: &[u32; N], n: usize, regs: &mut [Lanes]) {
        let Some((data, ptr, divisor)) = &self.source else {
            for (comp, reg) in &self.regs {
                regs[*reg as usize] = Lanes::splat(self.generic[*comp]);
            }
            return;
        };
        let mut element = *index;
        if *divisor > 0 {
            element = instance.map(|i| i / divisor);
        }
        let element = &element[..n];
        let ptr = AttribPointer {
            size: ptr.size.clamp(1, 4),
            offset: ptr.offset.max(0),
            ..*ptr
        };
        let float = !ptr.integer;
        for (comp, reg) in &self.regs {
            let out = &mut regs[*reg as usize];
            let from = (*data, &ptr, element, *comp);
            // The common formats, a whole component at a time.
            match (ptr.ty, ptr.normalized) {
                (g_ty::FLOAT, _) => column(from, out, f32::from_le_bytes),
                (g_ty::SHORT, false) if float => {
                    column(from, out, |b| f32::from(i16::from_le_bytes(b)));
                }
                (g_ty::UNSIGNED_SHORT, false) if float => {
                    column(from, out, |b| f32::from(u16::from_le_bytes(b)));
                }
                (g_ty::UNSIGNED_BYTE, false) if float => column(from, out, |[b]| f32::from(b)),
                (g_ty::UNSIGNED_BYTE, true) if float => {
                    column(from, out, |[b]| f32::from(b) / 255.0);
                }
                _ => {
                    for (l, element) in element.iter().enumerate() {
                        out.set(l, read_attrib(data, &ptr, *element as usize)[*comp]);
                    }
                }
            }
        }
    }
}

/// Read component `comp` of the vertices `element` with `decode`.
#[inline(always)]
fn column<const S: usize>(
    (data, ptr, element, comp): (&[u8], &AttribPointer, &[u32], usize),
    out: &mut Lanes,
    decode: impl Fn([u8; S]) -> f32,
) {
    let missing = if comp == 3 { 1.0 } else { 0.0 };
    if comp >= ptr.size as usize {
        *out = Lanes::splat(missing);
        return;
    }
    let stride = match ptr.stride {
        0 => S * ptr.size as usize,
        n => n as usize,
    };
    let data = data.get(ptr.offset as usize + comp * S..).unwrap_or(&[]);
    for (o, element) in out.as_flat_mut().iter_mut().zip(element) {
        let raw = data
            .get(*element as usize * stride..)
            .and_then(|rest| rest.first_chunk::<S>());
        *o = raw.map_or(missing, |raw| decode(*raw));
    }
}

/// Recent nanoseconds a draw's own thread spent waiting for the others at
/// the end: next to nothing on an idle machine, but many milliseconds when
/// new threads have to queue for a core.
static WAIT: AtomicU64 = AtomicU64::new(100_000);

/// Threads worth using for `nanoseconds` of work: starting one takes the
/// starter about 45 µs, so the time is least near the square root of the
/// ratio. Work that would gain less than the expected wait stays on one
/// thread; the estimate fades meanwhile, so it is tried again.
fn worker_count(nanoseconds: f64) -> usize {
    const START: f64 = 45_000.0;
    /// Longer than this nobody shall wait for script on the page.
    const LONG: f64 = 40_000_000.0;
    if ALONE.get() && nanoseconds < LONG {
        return 1;
    }
    let threads = ((nanoseconds / START).sqrt() as usize).min(cores());
    if threads < 2 {
        return 1;
    }
    let gain = nanoseconds - nanoseconds / threads as f64 - threads as f64 * START;
    let wait = WAIT.load(Relaxed);
    if gain < wait as f64 {
        WAIT.store(wait - wait / 32, Relaxed);
        return 1;
    }
    threads
}

fn note_wait(waited: Duration) {
    let (old, new) = (WAIT.load(Relaxed), waited.as_nanos() as u64);
    let mean = if new > old {
        old.midpoint(new)
    } else {
        old - (old - new) / 4
    };
    WAIT.store(mean, Relaxed);
}

thread_local! {
    /// What other threads worked for this one ([`take_helper_time`]).
    static HELPERS: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    /// [`draw_alone`].
    static ALONE: Cell<bool> = const { Cell::new(false) };
}

/// Whether drawing of this thread is not worth waking other cores for: many
/// threads are sooner done, but take more time in all.
pub fn draw_alone(alone: bool) {
    ALONE.set(alone);
}

/// Time other threads spent on this one's drawing since the last call.
pub fn take_helper_time() -> Duration {
    HELPERS.take()
}

/// Run every item of `work` on `threads` threads; each takes the next one
/// when it is done. `start` makes a thread's state.
fn run_parallel<T: Send, S, R: Send>(
    threads: usize,
    work: Vec<T>,
    start: impl Fn() -> S + Sync,
    run: impl Fn(&mut S, T) -> R + Sync,
) -> Vec<R> {
    let counted = lumen_common::tally::start();
    if threads <= 1 || work.len() <= 1 {
        let mut state = start();
        return work.into_iter().map(|item| run(&mut state, item)).collect();
    }
    let threads = threads.min(work.len());
    let count = work.len();
    let queue = Mutex::new(work.into_iter().enumerate());
    let worker = || {
        let mut state = start();
        let mut out = Vec::new();
        loop {
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((i, item)) = next else {
                return out;
            };
            out.push((i, run(&mut state, item)));
        }
    };
    let mut results: Vec<(usize, R)> = Vec::with_capacity(count);
    let timed = || {
        let start = Instant::now();
        (worker(), start.elapsed())
    };
    std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads).map(|_| scope.spawn(timed)).collect();
        results.extend(worker());
        let start = Instant::now();
        let mut helped = Duration::ZERO;
        for handle in others {
            let (done, took) = handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            results.extend(done);
            helped += took;
        }
        note_wait(start.elapsed());
        HELPERS.set(HELPERS.get() + helped);
        lumen_common::tally::add(counted, 1, || {
            format!("WebGL work on {threads} threads (alone: {})", ALONE.get())
        });
    });
    results.sort_unstable_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, r)| r).collect()
}

/// Shade `count` vertices: vertex `j` is `j % per_instance` of instance
/// `j / per_instance`, its index given by `index_of`.
fn shade_vertices(
    req: &DrawRequest<'_>,
    vs: &LaneProgram,
    draw_id: i32,
    count: usize,
    per_instance: usize,
    index_of: impl Fn(usize) -> u32 + Sync,
) -> Vertices {
    let mut fetches: Vec<AttribFetch<'_>> = Vec::new();
    let mut slots: Vec<usize> = Vec::new();
    let (mut vertex_id, mut instance_id) = (None, None);
    for (input, reg) in &vs.inputs {
        match input {
            Input::Attrib(loc, comp) => {
                let loc = *loc as usize;
                if loc >= ATTRIB_SLOTS {
                    continue;
                }
                let at = slots.iter().position(|l| *l == loc).unwrap_or_else(|| {
                    let source = req.vao.pointers[loc]
                        .filter(|_| req.vao.enabled[loc])
                        .and_then(|ptr| {
                            let buffer = req.buffers.get(&ptr.buffer)?;
                            Some((&buffer.data[..], ptr, req.vao.divisors[loc]))
                        });
                    slots.push(loc);
                    fetches.push(AttribFetch {
                        source,
                        generic: req.state.attrib_values[loc],
                        regs: Vec::new(),
                    });
                    fetches.len() - 1
                });
                fetches[at].regs.push((usize::from(*comp), *reg));
            }
            Input::VertexId => vertex_id = Some(*reg as usize),
            Input::InstanceId => instance_id = Some(*reg as usize),
            _ => {}
        }
    }
    let uniforms = &req.program.uniform_values[..];
    let values = vs.uniform_values(uniforms, [1.0; 2], draw_id);
    let stride = vs.varyings.len();
    let shade = |machine: &mut Machine<'_>, range: Range<usize>| -> Vertices {
        let n = range.len();
        let mut out = Vertices {
            clip: vec![[0.0; 4]; n],
            point_size: vec![0.0; n],
            vary: vec![0.0; n * stride],
            stride,
        };
        let mut vertex = range.start % per_instance;
        let mut current = (range.start / per_instance) as u32;
        for (batch, start) in range.clone().step_by(N).enumerate() {
            let n = N.min(range.end - start);
            let (mut index, mut instance) = ([0; N], [0; N]);
            for l in 0..n {
                index[l] = index_of(vertex);
                instance[l] = current;
                vertex += 1;
                if vertex == per_instance {
                    (vertex, current) = (0, current + 1);
                }
            }
            for f in &fetches {
                f.read(&index, &instance, n, &mut machine.regs);
            }
            for (reg, ids) in [(vertex_id, &index), (instance_id, &instance)] {
                if let Some(reg) = reg {
                    for (o, id) in machine.regs[reg].as_flat_mut().iter_mut().zip(ids) {
                        *o = f32::from_bits(*id);
                    }
                }
            }
            machine.run(lanes::first(n));
            let at = batch * N;
            if let Some((position, size)) = &vs.position {
                for (k, reg) in position.iter().enumerate() {
                    for (l, v) in machine.reg(*reg).as_flat()[..n].iter().enumerate() {
                        out.clip[at + l][k] = *v;
                    }
                }
                out.point_size[at..at + n].copy_from_slice(&machine.reg(*size).as_flat()[..n]);
            }
            for (k, (_, reg)) in vs.varyings.iter().enumerate() {
                for (l, v) in machine.reg(*reg).as_flat()[..n].iter().enumerate() {
                    out.vary[(at + l) * stride + k] = *v;
                }
            }
        }
        out
    };
    let threads = worker_count(count as f64 * f64::from(20.0 + vs.weight()));
    let start = || Machine::new(vs, uniforms, &values, req.samplers, false);
    if threads <= 1 {
        return shade(&mut start(), 0..count);
    }
    let per = count.div_ceil(threads * 4).next_multiple_of(N);
    let ranges = (0..count)
        .step_by(per)
        .map(|s| s..(s + per).min(count))
        .collect();
    let parts = run_parallel(threads, ranges, start, shade);
    let mut all = Vertices {
        clip: Vec::with_capacity(count),
        point_size: Vec::with_capacity(count),
        vary: Vec::with_capacity(count * stride),
        stride,
    };
    for part in parts {
        all.clip.extend(part.clip);
        all.point_size.extend(part.point_size);
        all.vary.extend(part.vary);
    }
    all
}

/// Draw `call` into `targets`.
pub fn draw(req: &DrawRequest<'_>, targets: &mut Targets<'_>, call: &DrawCall) -> DrawResult {
    let mut result = DrawResult::default();
    let Ok(program) = req.program.lanes() else {
        return result;
    };
    if call.count <= 0 || call.count > 16_000_000 || call.instances == 0 {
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
    // Indexed draws shade every distinct vertex once (a GPU's post-transform
    // cache): meshes share each vertex between ~6 triangles.
    let mut slots: Vec<u32> = Vec::new();
    let mut fetch: Vec<u32> = Vec::new();
    // The vertices are those from `range.start` on.
    let mut range = 0..0;
    let mut restarts = false;
    let indexed = indices.is_some();
    if let Some(mut list) = indices {
        let (mut min, mut max) = (u32::MAX, 0);
        for &index in &list {
            if Some(index) == restart_value {
                restarts = true;
            } else {
                (min, max) = (min.min(index), max.max(index));
            }
        }
        let used = u64::from(max) + 1 - u64::from(min.min(max));
        let max = max as usize;
        if used <= list.len() as u64 {
            // Meshes usually use all vertices of a range.
            for index in &mut list {
                *index = if Some(*index) == restart_value {
                    u32::MAX
                } else {
                    *index - min
                };
            }
            slots = list;
            range = min..max as u32 + 1;
        } else if max < list.len() * 4 + 4096 {
            slots.reserve(list.len());
            let mut remap = vec![u32::MAX; max + 1];
            for &index in &list {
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
            slots.reserve(list.len());
            let mut remap = HashMap::with_capacity(list.len());
            for &index in &list {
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
    let per_instance = if !indexed {
        vertex_count
    } else if range.is_empty() {
        fetch.len()
    } else {
        range.len()
    };
    let instances = call.instances as usize;
    let shade_count = per_instance * instances;
    if shade_count == 0 || shade_count > 32_000_000 {
        return result;
    }
    let bytes = shade_count * (20 + 4 * program.vs.varyings.len());
    if bytes > MAX_VERTEX_BYTES || vertex_count as u64 * u64::from(call.instances) > MAX_INDICES {
        result.out_of_memory = true;
        return result;
    }
    let first = if indexed {
        range.start
    } else {
        call.first.max(0) as u32
    };
    let vertices = shade_vertices(
        req,
        &program.vs,
        call.draw_id,
        shade_count,
        per_instance,
        |k| fetch.get(k).copied().unwrap_or(first + k as u32),
    );
    // Primitive assembly: segments split at restart indices.
    let mut segments: Vec<Range<usize>> = Vec::new();
    {
        let mut start = 0;
        #[allow(clippy::needless_range_loop)] // `slots` is empty when not indexed
        for i in 0..if restarts { vertex_count } else { 0 } {
            if slots[i] == u32::MAX {
                segments.push(start..i);
                start = i + 1;
            }
        }
        segments.push(start..vertex_count);
    }
    let values = program.fs.uniform_values(
        &req.program.uniform_values,
        [req.scale_x, req.scale_y],
        call.draw_id,
    );
    let mut assembly = Assembly {
        ctx: FragCtx::new(req, program, &values, targets),
        tf: req.tf,
        shaded: vertices.clip.len(),
        vertices,
        targets,
        tris: Vec::new(),
        lines: Vec::new(),
        points: Vec::new(),
        projected: Vec::new(),
        result,
    };
    if call.mode == g::TRIANGLES {
        let count = vertex_count / 3 * instances;
        assembly.tris.reserve_exact(count.min(CHUNK));
    }
    for inst in 0..instances {
        let base = (inst * per_instance) as u32;
        let at = |i: usize| base + if indexed { slots[i] } else { i as u32 };
        for seg in &segments {
            let (s, n) = (seg.start, seg.len());
            match call.mode {
                g::TRIANGLES => {
                    for i in (0..n.saturating_sub(2)).step_by(3) {
                        assembly.triangle([at(s + i), at(s + i + 1), at(s + i + 2)]);
                    }
                }
                g::TRIANGLE_STRIP => {
                    for i in 0..n.saturating_sub(2) {
                        if i % 2 == 0 {
                            assembly.triangle([at(s + i), at(s + i + 1), at(s + i + 2)]);
                        } else {
                            assembly.triangle([at(s + i + 1), at(s + i), at(s + i + 2)]);
                        }
                    }
                }
                g::TRIANGLE_FAN => {
                    for i in 1..n.saturating_sub(1) {
                        assembly.triangle([at(s), at(s + i), at(s + i + 1)]);
                    }
                }
                g::LINES => {
                    for i in (0..n.saturating_sub(1)).step_by(2) {
                        assembly.line([at(s + i), at(s + i + 1)]);
                    }
                }
                g::LINE_STRIP | g::LINE_LOOP => {
                    for i in 0..n.saturating_sub(1) {
                        assembly.line([at(s + i), at(s + i + 1)]);
                    }
                    if call.mode == g::LINE_LOOP && n > 2 {
                        assembly.line([at(s + n - 1), at(s)]);
                    }
                }
                g::POINTS => {
                    for i in 0..n {
                        assembly.point(at(s + i));
                    }
                }
                _ => {}
            }
        }
    }
    assembly.flush();
    assembly.result
}

/// Primitives a draw collects before it clips and shades them.
const CHUNK: usize = 1 << 16;
/// Visible triangles shaded at a time.
const VISIBLE: usize = 1 << 14;
/// Memory for the shaded vertices of a draw.
const MAX_VERTEX_BYTES: usize = 1 << 30;
/// Vertices of all instances of a draw.
const MAX_INDICES: u64 = 1 << 28;

/// The primitives of a draw on their way to the targets.
struct Assembly<'a, 't, 'd> {
    ctx: FragCtx<'a>,
    tf: Option<&'a TfSpec>,
    vertices: Vertices,
    /// Vertices the vertex shader made; clipping appends more.
    shaded: usize,
    targets: &'t mut Targets<'d>,
    tris: Vec<[u32; 3]>,
    lines: Vec<[u32; 2]>,
    points: Vec<u32>,
    /// The vertices in window space (as far as they are needed).
    projected: Vec<Projected>,
    result: DrawResult,
}

impl Assembly<'_, '_, '_> {
    fn triangle(&mut self, v: [u32; 3]) {
        self.tris.push(v);
        if self.tris.len() == CHUNK {
            self.flush();
        }
    }

    fn line(&mut self, v: [u32; 2]) {
        self.lines.push(v);
        if self.lines.len() == CHUNK {
            self.flush();
        }
    }

    fn point(&mut self, v: u32) {
        self.points.push(v);
        if self.points.len() == CHUNK {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if let Some(tf) = self.tf {
            self.capture(tf);
        }
        if !self.ctx.state.rasterizer_discard {
            self.shade();
        }
        self.tris.clear();
        self.lines.clear();
        self.points.clear();
    }

    fn shade(&mut self) {
        let Assembly {
            ctx,
            vertices,
            targets,
            tris,
            lines,
            points,
            projected,
            result,
            ..
        } = self;
        if !tris.is_empty() && projected.is_empty() {
            projected.extend(vertices.clip.iter().map(|clip| ctx.window(*clip)));
        }
        // Clip and set up triangles.
        let mut geoms: Vec<Triangle> = Vec::new();
        for tri in tris.iter() {
            clip_triangle(ctx, vertices, projected, *tri, &mut geoms);
            if geoms.len() >= VISIBLE {
                result.samples += shade_triangles(ctx, targets, vertices, &geoms);
                geoms.clear();
            }
        }
        if !geoms.is_empty() {
            result.samples += shade_triangles(ctx, targets, vertices, &geoms);
        }
        if !lines.is_empty() || !points.is_empty() {
            let segments: Vec<Segment> = lines
                .iter()
                .filter_map(|[a, b]| clip_line(ctx, vertices, *a as usize, *b as usize))
                .collect();
            let mut band = Band::whole(targets);
            let mut shader = FragShader::new(ctx, vertices, &geoms, false);
            for s in &segments {
                shader.line(&mut band, s);
            }
            for p in points.iter() {
                shader.point(&mut band, *p as usize);
            }
            shader.flush(&mut band);
            result.samples += shader.samples;
        }
        vertices.truncate(self.shaded);
        projected.truncate(self.shaded);
    }

    /// Transform feedback: append the vertices of the collected primitives.
    fn capture(&mut self, tf: &TfSpec) {
        let program = self.ctx.program;
        let order = self
            .tris
            .iter()
            .flatten()
            .chain(self.lines.iter().flatten())
            .chain(&self.points);
        for v in order.map(|v| *v as usize) {
            let captured = &mut self.result.captured;
            for item in &tf.items {
                match *item {
                    TfItem::Position => captured.extend(self.vertices.clip[v]),
                    TfItem::PointSize => captured.push(self.vertices.point_size[v]),
                    TfItem::Varying(off, n) => {
                        let vary = self.vertices.vary(v);
                        for slot in off..off + n {
                            let at = program.vs.varyings.iter().position(|(s, _)| *s == slot);
                            captured.push(at.map_or(0.0, |i| vary[i]));
                        }
                    }
                }
            }
        }
    }
}

struct FragCtx<'a> {
    program: &'a LinkedLanes,
    uniforms: &'a [f32],
    /// Per-draw values of the fragment program.
    values: &'a [f32],
    state: &'a GlState,
    samplers: &'a [Option<Sampler<'a>>],
    scale_x: f32,
    scale_y: f32,
    quads: bool,
    /// Depth/stencil tests can run before the fragment shader.
    early: bool,
    discards: bool,
    /// Some outcome of the tests changes the stencil buffer.
    stencil_writes: bool,
    /// Early tests may miss writes of fragments that are still in the
    /// batch: true when that cannot turn a pass into a fail.
    reorders: bool,
    /// Pixels fragments may touch (viewport ∩ scissor ∩ target), inclusive.
    bounds: (i32, i32, i32, i32),
    /// Where the samples of a pixel are, from its centre (×256).
    offsets: &'static [[i64; 2]],
    /// The farthest of them along an axis.
    reach: i64,
}

impl<'a> FragCtx<'a> {
    fn new(
        req: &DrawRequest<'a>,
        program: &'a LinkedLanes,
        values: &'a [f32],
        targets: &Targets<'_>,
    ) -> FragCtx<'a> {
        let state = req.state;
        let offsets = msaa::offsets(targets.samples);
        // Fragments can lose samples after the shader ran.
        let masks = offsets.len() > 1 && (state.sample_alpha_to_coverage || state.sample_coverage);
        let fs = req.program.fs.as_ref().expect("linked program");
        let early = !fs.writes_frag_depth;
        let stencil_writes = state.stencil_test
            && state.stencil.iter().any(|f| {
                // Replacing a value by the reference it equals keeps it.
                let equal = f.func == g::EQUAL && f.write_mask & !f.value_mask & 0xFF == 0;
                let keeps = |op: u32| op == g::KEEP || op == g::REPLACE && equal;
                f.write_mask & 0xFF != 0
                    && (f.fail != g::KEEP || !keeps(f.zfail) || !keeps(f.zpass))
            });
        let v = &state.viewport;
        let (sx, sy) = (req.scale_x, req.scale_y);
        let mut x0 = (v[0] as f32 * sx).floor() as i32;
        let mut y0 = (v[1] as f32 * sy).floor() as i32;
        let mut x1 = ((v[0] + v[2]) as f32 * sx).ceil() as i32 - 1;
        let mut y1 = ((v[1] + v[3]) as f32 * sy).ceil() as i32 - 1;
        if state.scissor_test {
            let s = &state.scissor;
            x0 = x0.max((s[0] as f32 * sx).floor() as i32);
            y0 = y0.max((s[1] as f32 * sy).floor() as i32);
            x1 = x1.min(((s[0] + s[2]) as f32 * sx).ceil() as i32 - 1);
            y1 = y1.min(((s[1] + s[3]) as f32 * sy).ceil() as i32 - 1);
        }
        FragCtx {
            program,
            uniforms: &req.program.uniform_values,
            values,
            state,
            samplers: req.samplers,
            scale_x: sx,
            scale_y: sy,
            quads: req.quads,
            early,
            discards: fs.has_discard || masks,
            stencil_writes,
            // LESS and its kind only reject more as the buffer fills.
            reorders: !early
                || !stencil_writes
                    && !(state.depth_test && state.depth_mask && state.depth_func == g::NOTEQUAL),
            bounds: (
                x0.max(0),
                y0.max(0),
                x1.min(targets.width as i32 - 1),
                y1.min(targets.height as i32 - 1),
            ),
            offsets,
            reach: offsets.iter().flatten().map(|v| v.abs()).max().unwrap_or(0),
        }
    }

    /// What triangle setup needs of a vertex.
    fn window(&self, clip: [f32; 4]) -> Projected {
        let mut out = Projected {
            code: 0,
            p: [0; 2],
            z: 0.0,
            iw: 0.0,
        };
        // (`PLANES`; NaN is outside.)
        let [x, y, z, w] = clip;
        let inside = [
            w >= -z,
            w >= z,
            GUARD * w >= -x,
            GUARD * w >= x,
            GUARD * w >= -y,
            GUARD * w >= y,
        ];
        for (i, inside) in inside.into_iter().enumerate() {
            out.code |= u16::from(!inside) << i;
        }
        match self.project(clip) {
            Some((p, z, iw)) => {
                // (To the nearest: `f64` holds the sum exactly.)
                // (Positions beyond `i32` are clipped.)
                let p = p.map(|v| {
                    let v = f64::from(v * SUBPIXEL);
                    (v + 0.5f64.copysign(v)) as i64
                });
                out.p = p.map(|v| v as i32);
                (out.z, out.iw) = (z, iw);
                if iw > 0.0 {
                    let (x0, y0, x1, y1) = self.bounds;
                    // Before the first and behind the last sample.
                    let low = |v: i32| i64::from(v) * 256 + 128 - self.reach;
                    let high = |v: i32| i64::from(v) * 256 + 128 + self.reach;
                    out.code |= u16::from(p[0] < low(x0)) << 7
                        | u16::from(p[0] > high(x1)) << 8
                        | u16::from(p[1] < low(y0)) << 9
                        | u16::from(p[1] > high(y1)) << 10;
                }
            }
            None => out.code |= UNPROJECTABLE,
        }
        out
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

/// Clip planes: near, far and the guard band. A point is inside when
/// `plane · position ≥ 0`.
const PLANES: [[f32; 4]; 6] = [
    [0.0, 0.0, 1.0, 1.0],
    [0.0, 0.0, -1.0, 1.0],
    [1.0, 0.0, 0.0, GUARD],
    [-1.0, 0.0, 0.0, GUARD],
    [0.0, 1.0, 0.0, GUARD],
    [0.0, -1.0, 0.0, GUARD],
];

fn distance(plane: &[f32; 4], c: &[f32; 4]) -> f32 {
    plane[0] * c[0] + plane[1] * c[1] + plane[2] * c[2] + plane[3] * c[3]
}

/// Bit of [`Projected::code`]: the position has no place in the window.
const UNPROJECTABLE: u16 = 1 << 6;
/// Its bits that call for clipping; the ones above only say on which sides
/// of the visible pixels the vertex is.
const CLIPPED: u16 = 0x7F;

/// A vertex in window space.
#[derive(Clone, Copy)]
struct Projected {
    /// The planes the vertex is outside of, one bit each.
    code: u16,
    /// Fixed-point position (×256).
    p: [i32; 2],
    z: f32,
    iw: f32,
}

/// A triangle that may cover pixels. (Draws have many: it is small.)
struct Triangle {
    /// Fixed-point window positions (×256), CCW (positive area). The guard
    /// band keeps them small.
    p: [[i32; 2]; 3],
    z: [f32; 3],
    iw: [f32; 3],
    /// Vertex indices (into the draw's vertex list), in CCW order.
    v: [u32; 3],
    /// Flat varyings come from this vertex.
    provoking: u32,
    offset: f32,
    /// First and last column and row (targets have at most 8192).
    x: [i16; 2],
    y: [i16; 2],
    front: bool,
}

/// A [`Triangle`] with what walking its pixels needs.
struct TriGeom {
    p: [[i64; 2]; 3],
    inv_area: f64,
    /// Change of each edge function per pixel to the right.
    step: [f64; 3],
    /// Top-left-rule ownership of each edge (pixels exactly on it).
    owns: [bool; 3],
    z: [f32; 3],
    front: bool,
    min_x: i32,
    max_x: i32,
    offset: f32,
}

/// Clip a triangle against the near/far planes and the guard band, then
/// set up the resulting triangles.
fn clip_triangle(
    ctx: &FragCtx<'_>,
    verts: &mut Vertices,
    projected: &mut Vec<Projected>,
    tri: [u32; 3],
    out: &mut Vec<Triangle>,
) {
    let tri = tri.map(|v| v as usize);
    let provoking = tri[2];
    let corners = tri.map(|v| projected[v]);
    let [a, b, c] = corners.map(|p| p.code);
    if a & b & c != 0 {
        return;
    }
    if (a | b | c) & CLIPPED == 0 {
        out.extend(triangle_geom(ctx, corners, tri, provoking));
        return;
    }
    let mut poly: Vec<usize> = tri.to_vec();
    for (i, plane) in PLANES.iter().enumerate() {
        if (a | b | c) & (1 << i) == 0 || poly.len() < 3 {
            continue;
        }
        let mut next = Vec::with_capacity(poly.len() + 2);
        for k in 0..poly.len() {
            let a = poly[k];
            let b = poly[(k + 1) % poly.len()];
            let da = distance(plane, &verts.clip[a]);
            let db = distance(plane, &verts.clip[b]);
            let a_in = da >= 0.0;
            let b_in = db >= 0.0;
            if a_in {
                next.push(a);
            }
            if a_in != b_in {
                next.push(verts.lerp(a, b, da / (da - db)));
            }
        }
        poly = next;
    }
    projected.extend(verts.clip[projected.len()..].iter().map(|c| ctx.window(*c)));
    for k in 1..poly.len().saturating_sub(1) {
        let v = [poly[0], poly[k], poly[k + 1]];
        out.extend(triangle_geom(ctx, v.map(|v| projected[v]), v, provoking));
    }
}

fn edge_fx(a: [i64; 2], b: [i64; 2], p: [i64; 2]) -> i64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// Set up triangle `v` (culling, orientation, bounds); `None` when nothing
/// of it is drawn.
fn triangle_geom(
    ctx: &FragCtx<'_>,
    corners: [Projected; 3],
    v: [usize; 3],
    provoking: usize,
) -> Option<Triangle> {
    if corners.iter().any(|c| c.code & UNPROJECTABLE != 0) {
        return None;
    }
    let mut p = corners.map(|c| c.p.map(i64::from));
    let (bx0, by0, bx1, by1) = ctx.bounds;
    // Pixels whose centre (or a sample) lies within the corners' box: most
    // triangles of a fine mesh have none.
    let reach = ctx.reach;
    let range = |k: usize, low: i32, high: i32| {
        let [a, b, c] = p.map(|p| p[k]);
        let first = (a.min(b).min(c) + 127 - reach) >> 8;
        let last = (a.max(b).max(c) - 128 + reach) >> 8;
        (
            first.max(i64::from(low)) as i32,
            last.min(i64::from(high)) as i32,
        )
    };
    let (min_x, max_x) = range(0, bx0, bx1);
    let (min_y, max_y) = range(1, by0, by1);
    if max_x < min_x || max_y < min_y {
        return None;
    }
    let mut z = corners.map(|c| c.z);
    let mut iw = corners.map(|c| c.iw);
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
    // A box of one pixel often misses the pixel's centre.
    if reach == 0 && (min_x, min_y) == (max_x, max_y) {
        let centre = [min_x, min_y].map(|v| i64::from(v) * 256 + 128);
        let covers = [(1, 2), (2, 0), (0, 1)]
            .into_iter()
            .all(|(a, b)| edge_fx(p[a], p[b], centre) >= i64::from(!owns_edge(p[a], p[b])));
        if !covers {
            return None;
        }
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
    Some(Triangle {
        p: p.map(|p| p.map(|v| v as i32)),
        z,
        iw,
        v: v.map(|v| v as u32),
        provoking: provoking as u32,
        offset,
        x: [min_x as i16, max_x as i16],
        y: [min_y as i16, max_y as i16],
        front,
    })
}

/// Whether points on the edge from `a` to `b` belong to the triangle: left
/// edges (going down) and top edges (horizontal, going left) do.
#[inline]
fn owns_edge(a: [i64; 2], b: [i64; 2]) -> bool {
    b[1] < a[1] || (b[1] == a[1] && b[0] < a[0])
}

/// Shade `tris` in order. The rows are split into bands; each band walks
/// its triangles in submission order (depth and blending depend on it).
fn shade_triangles(
    ctx: &FragCtx<'_>,
    targets: &mut Targets<'_>,
    verts: &Vertices,
    tris: &[Triangle],
) -> u64 {
    let Some(min_y) = tris.iter().map(|t| t.y[0]).min() else {
        return 0;
    };
    let max_y = tris.iter().map(|t| t.y[1]).max().unwrap_or(min_y);
    let (mut min_y, max_y) = (i32::from(min_y), i32::from(max_y));
    if ctx.quads {
        min_y &= !1;
    }
    let pixels: i64 = tris
        .iter()
        .map(|t| i64::from(t.y[1] - t.y[0] + 1) * i64::from(t.x[1] - t.x[0] + 1) / 2)
        .sum();
    let rows = (max_y - min_y + 1) as usize;
    let per_pixel = f64::from(10.0 + ctx.program.fs.weight());
    let threads = worker_count(pixels as f64 * per_pixel + tris.len() as f64 * 120.0);
    if threads <= 1 || rows < 4 {
        let mut shader = FragShader::new(ctx, verts, tris, ctx.quads);
        for mut band in Band::split(targets, min_y, max_y, rows) {
            for i in 0..tris.len() {
                shader.triangle(&mut band, i);
            }
            shader.flush(&mut band);
        }
        return shader.samples;
    }
    // More bands than threads: their costs differ.
    let per = rows.div_ceil(threads * 4).next_multiple_of(2).max(4);
    let bands = Band::split(targets, min_y, max_y, per);
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); bands.len()];
    for (i, t) in tris.iter().enumerate() {
        let from = (i32::from(t.y[0]) - min_y) as usize / per;
        let to = (i32::from(t.y[1]) - min_y) as usize / per;
        for list in &mut lists[from..=to] {
            list.push(i as u32);
        }
    }
    let work: Vec<_> = bands.into_iter().zip(lists).collect();
    run_parallel(
        threads,
        work,
        || FragShader::new(ctx, verts, tris, ctx.quads),
        |shader, (mut band, list)| {
            for i in list {
                shader.triangle(&mut band, i as usize);
            }
            shader.flush(&mut band);
            std::mem::take(&mut shader.samples)
        },
    )
    .into_iter()
    .sum()
}

/// Rows `first_row..first_row + rows` of every target.
struct Band<'a> {
    colors: Vec<Option<(TargetData<'a>, Format)>>,
    depth: Option<&'a mut [f32]>,
    stencil: Option<&'a mut [u8]>,
    first_row: i32,
    rows: i32,
    /// Texels per row and per pixel.
    width: usize,
    samples: usize,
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
        let samples = targets.samples.max(1) as usize;
        let width = targets.width as usize * samples;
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
                samples,
            });
            row += ranges[i] as i32;
        }
        bands
    }

    fn contains_row(&self, y: i32) -> bool {
        y >= self.first_row && y < self.first_row + self.rows
    }

    /// Of the pixel's first texel in the planes.
    fn index(&self, x: i32, y: i32) -> usize {
        (y - self.first_row) as usize * self.width + x as usize * self.samples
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

/// Lanes of `mask` whose pixel a lower lane of `mask` has too.
fn repeated(at: &[u32; N], mask: Mask) -> Mask {
    let mut out = 0;
    for l in bits(mask) {
        let mut same = 0;
        for (c, chunk) in at.as_chunks::<4>().0.iter().enumerate() {
            let mut hits = 0;
            for (i, other) in chunk.iter().enumerate() {
                hits |= u32::from(*other == at[l]) << i;
            }
            same |= hits << (4 * c);
        }
        out |= Mask::from(same & mask & ((1 << l) - 1) != 0) << l;
    }
    out
}

/// Write the colours `src` of the lanes in `mask` to pixels `at`, in lane
/// order. `distinct`: no pixel occurs twice.
fn write_colors(
    state: &GlState,
    data: &mut TargetData<'_>,
    format: Format,
    at: &[u32; N],
    mask: Mask,
    mut src: [Lanes; 4],
    distinct: bool,
) {
    let c = format.channels as usize;
    let blend = state.blend && !format.is_integer();
    if format.srgb {
        for l in bits(mask) {
            write_color(state, data, format, at[l] as usize, src.map(|c| c.get(l)));
        }
        return;
    }
    if blend && !distinct {
        // Fragments for a pixel an earlier lane writes wait for it.
        let mut rest = mask;
        while rest != 0 {
            let later = repeated(at, rest);
            write_colors(state, data, format, at, rest & !later, src, true);
            rest = later;
        }
        return;
    }
    let pixel = |l: usize| at[l] as usize * c;
    if blend {
        let mut dst = [Lanes::ZERO, Lanes::ZERO, Lanes::ZERO, Lanes::splat(1.0)];
        match &*data {
            TargetData::U8(bytes) => {
                for l in bits(mask) {
                    for (d, v) in dst.iter_mut().zip(&bytes[pixel(l)..pixel(l) + c]) {
                        d.set(l, f32::from(*v) / 255.0);
                    }
                }
                for v in src.iter_mut().flat_map(Lanes::as_flat_mut) {
                    *v = unorm(*v);
                }
            }
            TargetData::F32(values) => {
                for l in bits(mask) {
                    for (d, v) in dst.iter_mut().zip(&values[pixel(l)..pixel(l) + c]) {
                        d.set(l, *v);
                    }
                }
            }
        }
        src = blend_lanes(state, &src, &dst);
    }
    match data {
        TargetData::U8(bytes) => {
            let mut out = [[0u8; N]; 4];
            for (k, (out, v)) in out.iter_mut().zip(&src).enumerate().take(c) {
                *out = quantize_lanes(format, k, v);
            }
            let all = state.color_mask[..c].iter().all(|m| *m);
            for l in bits(mask) {
                let px = &mut bytes[pixel(l)..pixel(l) + c];
                if all && let Ok(px) = <&mut [u8; 4]>::try_from(&mut *px) {
                    *px = [out[0][l], out[1][l], out[2][l], out[3][l]];
                    continue;
                }
                for (k, px) in px.iter_mut().enumerate() {
                    if state.color_mask[k] {
                        *px = out[k][l];
                    }
                }
            }
        }
        TargetData::F32(values) => {
            for l in bits(mask) {
                let px = &mut values[pixel(l)..pixel(l) + c];
                for (k, px) in px.iter_mut().enumerate() {
                    if state.color_mask[k] {
                        *px = to_float_format(format, k, src[k].get(l));
                    }
                }
            }
        }
    }
}

/// A colour component for a normalized format.
#[inline(always)]
fn unorm(v: f32) -> f32 {
    let v = if v > 0.0 { v } else { 0.0 };
    if v > 1.0 { 1.0 } else { v }
}

#[inline]
fn to_float_format(format: Format, k: usize, v: f32) -> f32 {
    match format.kind {
        Kind::Int | Kind::UInt => format.clamp_int(k, v),
        Kind::Unorm => v.clamp(0.0, 1.0),
        Kind::Snorm => v.clamp(-1.0, 1.0),
        _ => v,
    }
}

/// [`blend_colors`] for every lane.
fn blend_lanes(state: &GlState, src: &[Lanes; 4], dst: &[Lanes; 4]) -> [Lanes; 4] {
    let mut out = [Lanes::ZERO; 4];
    for (k, out) in out.iter_mut().enumerate() {
        let (eq, sf, df) = if k < 3 {
            (state.blend_eq_rgb, state.blend_src_rgb, state.blend_dst_rgb)
        } else {
            (
                state.blend_eq_alpha,
                state.blend_src_alpha,
                state.blend_dst_alpha,
            )
        };
        let sf = factor_lanes(sf, k, src, dst, state.blend_color);
        let df = factor_lanes(df, k, src, dst, state.blend_color);
        let each = out
            .as_flat_mut()
            .iter_mut()
            .zip(src[k].as_flat().iter().zip(sf.as_flat()))
            .zip(dst[k].as_flat().iter().zip(df.as_flat()));
        macro_rules! run {
            ($f:expr) => {
                for ((o, (s, sf)), (d, df)) in each {
                    *o = $f(*s, *d, *s * *sf, *d * *df);
                }
            };
        }
        match eq {
            g::FUNC_SUBTRACT => run!(|_, _, s: f32, d: f32| s - d),
            g::FUNC_REVERSE_SUBTRACT => run!(|_, _, s: f32, d: f32| d - s),
            // MIN/MAX ignore the factors.
            g::MIN => run!(|s: f32, d: f32, _, _| s.min(d)),
            g::MAX => run!(|s: f32, d: f32, _, _| s.max(d)),
            _ => run!(|_, _, s: f32, d: f32| s + d),
        }
    }
    out
}

/// Channel `k` of [`blend_factor`] for every lane.
fn factor_lanes(
    factor: u32,
    k: usize,
    src: &[Lanes; 4],
    dst: &[Lanes; 4],
    constant: [f32; 4],
) -> Lanes {
    let inverse = |v: &Lanes| {
        let mut out = *v;
        for v in out.as_flat_mut() {
            *v = 1.0 - *v;
        }
        out
    };
    match factor {
        g::ZERO => Lanes::ZERO,
        g::SRC_COLOR => src[k],
        g::ONE_MINUS_SRC_COLOR => inverse(&src[k]),
        g::SRC_ALPHA => src[3],
        g::ONE_MINUS_SRC_ALPHA => inverse(&src[3]),
        g::DST_ALPHA => dst[3],
        g::ONE_MINUS_DST_ALPHA => inverse(&dst[3]),
        g::DST_COLOR => dst[k],
        g::ONE_MINUS_DST_COLOR => inverse(&dst[k]),
        g::CONSTANT_COLOR => Lanes::splat(constant[k]),
        g::ONE_MINUS_CONSTANT_COLOR => Lanes::splat(1.0 - constant[k]),
        g::CONSTANT_ALPHA => Lanes::splat(constant[3]),
        g::ONE_MINUS_CONSTANT_ALPHA => Lanes::splat(1.0 - constant[3]),
        g::SRC_ALPHA_SATURATE if k < 3 => {
            let mut out = inverse(&dst[3]);
            for (o, s) in out.as_flat_mut().iter_mut().zip(src[3].as_flat()) {
                *o = s.min(*o);
            }
            out
        }
        _ => Lanes::splat(1.0),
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
                    px[k] = to_float_format(format, k, out[k]);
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

/// Component `k` of every lane as a byte.
#[inline]
fn quantize_lanes(format: Format, k: usize, v: &Lanes) -> [u8; N] {
    let mut out = [0; N];
    let bits = format.bits[k];
    if bits > 0 && bits < 8 {
        for (o, v) in out.iter_mut().zip(v.as_flat()) {
            *o = quantize(format, k, unorm(*v));
        }
    } else {
        for (o, v) in out.iter_mut().zip(v.as_flat()) {
            // The integer ends up in the low mantissa bits.
            *o = (lanes::round(unorm(*v) * 255.0) + 8_388_608.0).to_bits() as u8;
        }
    }
    out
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

/// What the lanes from `start` on belong to.
#[derive(Clone, Copy)]
struct Run {
    start: usize,
    source: Source,
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    /// Index into the draw's triangles.
    Triangle(u32),
    /// Clipped end points.
    /// End points and provoking vertex.
    Line(usize, usize, usize),
    Point(usize),
}

/// Collects fragments into batches, shades and writes them in submission
/// order.
struct FragShader<'a> {
    ctx: &'a FragCtx<'a>,
    verts: &'a Vertices,
    tris: &'a [Triangle],
    machine: Machine<'a>,
    /// Lanes in use.
    n: usize,
    runs: Vec<Run>,
    /// Lanes that are fragments of the primitive (the others are helpers).
    cover: Mask,
    front: Mask,
    x: [i32; N],
    y: [i32; N],
    /// Pixel in the band.
    at: [u32; N],
    depth: Lanes,
    /// Triangles: screen barycentrics. Lines: end point weights over w.
    /// Points: `gl_PointCoord`.
    bary: [Lanes; 3],
    samples: u64,
    /// The samples of the lanes (multisampled targets).
    multi: Option<Box<Samples>>,
}

impl<'a> FragShader<'a> {
    fn new(
        ctx: &'a FragCtx<'a>,
        verts: &'a Vertices,
        tris: &'a [Triangle],
        quads: bool,
    ) -> FragShader<'a> {
        FragShader {
            ctx,
            verts,
            tris,
            machine: Machine::new(
                &ctx.program.fs,
                ctx.uniforms,
                ctx.values,
                ctx.samplers,
                quads,
            ),
            n: 0,
            runs: Vec::new(),
            cover: 0,
            front: 0,
            x: [0; N],
            y: [0; N],
            at: [0; N],
            depth: Lanes::ZERO,
            bary: [Lanes::ZERO; 3],
            samples: 0,
            multi: (ctx.offsets.len() > 1).then(Box::default),
        }
    }

    /// Start adding fragments of `source`.
    fn begin(&mut self, band: &mut Band<'_>, source: Source) {
        if self.n > 0 && !self.ctx.reorders {
            self.flush(band);
        }
        match self.runs.last_mut() {
            Some(run) if run.start == self.n => run.source = source,
            _ => self.runs.push(Run {
                start: self.n,
                source,
            }),
        }
    }

    /// The early depth and stencil tests: whether the fragment still has to
    /// be shaded.
    #[inline]
    fn early_test(&self, band: &mut Band<'_>, i: usize, depth: f32, front: bool) -> bool {
        let ctx = self.ctx;
        if !ctx.early {
            return true;
        }
        let test = depth_stencil_test(ctx.state, band, i, depth, front);
        if test != Test::Pass && !(ctx.discards && fail_writes_stencil(ctx.state, front, test)) {
            apply_stencil(ctx.state, band, i, front, test);
            return false;
        }
        true
    }

    /// Fill the next lane.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        x: i32,
        y: i32,
        at: usize,
        depth: f32,
        bary: [f32; 3],
        front: bool,
        cover: bool,
    ) {
        let l = self.n % N;
        self.x[l] = x;
        self.y[l] = y;
        self.at[l] = at as u32;
        self.depth.set(l, depth);
        for (d, b) in self.bary.iter_mut().zip(bary) {
            d.set(l, b);
        }
        self.cover |= Mask::from(cover) << l;
        self.front |= Mask::from(front) << l;
        self.n += 1;
    }

    /// Add the fragments of triangle `i` that lie in `band`.
    fn triangle(&mut self, band: &mut Band<'_>, i: usize) {
        let tri = &self.tris[i];
        let first = i32::from(tri.y[0]).max(band.first_row);
        let last = i32::from(tri.y[1]).min(band.first_row + band.rows - 1);
        if first > last {
            return;
        }
        let geom = &TriGeom::new(tri);
        self.begin(band, Source::Triangle(i as u32));
        let source = Source::Triangle(i as u32);
        if self.multi.is_some() {
            self.triangle_samples(band, geom, [first, last], source);
            return;
        }
        if self.machine.quads {
            let mut y = first & !1;
            while y <= last {
                let row = |y: i32| {
                    if (first..=last).contains(&y) {
                        geom.span(y)
                    } else {
                        (0, -1)
                    }
                };
                self.quad_rows(band, geom, y, [row(y), row(y + 1)], source);
                y += 2;
            }
            return;
        }
        for y in first..=last {
            let (from, to) = geom.span(y);
            let edges = geom.edges(from, y);
            let row = band.index(0, y);
            for x in from..=to {
                let bary = geom.bary(edges, (x - from) as f64);
                let depth = frag_depth(geom, bary);
                let at = row + x as usize;
                if self.early_test(band, at, depth, geom.front) {
                    self.push(x, y, at, depth, bary, geom.front, true);
                    if self.n == N {
                        self.flush(band);
                        self.begin(band, source);
                    }
                }
            }
        }
    }

    /// Add the quads of rows `y` and `y + 1`, which the triangle covers
    /// over `spans`.
    fn quad_rows(
        &mut self,
        band: &mut Band<'_>,
        geom: &TriGeom,
        y: i32,
        spans: [(i32, i32); 2],
        source: Source,
    ) {
        let used = || spans.iter().filter(|s| s.0 <= s.1);
        let Some(from) = used().map(|s| s.0).min() else {
            return;
        };
        let from = from & !1;
        let to = used().map(|s| s.1).max().unwrap_or(from);
        let rows = [geom.edges(from, y), geom.edges(from, y + 1)];
        let mut x = from;
        while x <= to {
            let mut cover = [false; 4];
            let mut bary = [[0.0f32; 3]; 4];
            let mut depth = [0.0f32; 4];
            let mut any = false;
            for l in 0..4 {
                let (px, r) = (x + (l as i32 & 1), l >> 1);
                bary[l] = geom.bary(rows[r], (px - from) as f64);
                depth[l] = frag_depth(geom, bary[l]);
                if px >= spans[r].0 && px <= spans[r].1 {
                    let at = band.index(px, y + r as i32);
                    cover[l] = self.early_test(band, at, depth[l], geom.front);
                    any |= cover[l];
                }
            }
            if any {
                for l in 0..4 {
                    let (px, py) = (x + (l as i32 & 1), y + (l as i32 >> 1));
                    let at = if cover[l] { band.index(px, py) } else { 0 };
                    self.push(px, py, at, depth[l], bary[l], geom.front, cover[l]);
                }
                if self.n == N {
                    self.flush(band);
                    self.begin(band, source);
                }
            }
            x += 2;
        }
    }

    /// Shade the collected lanes and write the surviving fragments.
    fn flush(&mut self, band: &mut Band<'_>) {
        let n = std::mem::take(&mut self.n);
        let cover = std::mem::take(&mut self.cover);
        if n == 0 || self.machine.stuck {
            self.front = 0;
            self.runs.clear();
            return;
        }
        self.inputs(n);
        let alive = self.machine.run(lanes::first(n)) & cover;
        if self.multi.is_some() {
            self.finish_samples(band, alive);
        } else {
            self.finish(band, alive);
        }
        self.front = 0;
        self.runs.clear();
    }

    /// Set the fragment program's inputs for lanes `0..n`.
    fn inputs(&mut self, n: usize) {
        let program = self.ctx.program;
        // Weights of the vertices, perspective-correct, and 1/w.
        let mut weights = self.bary;
        let mut over_w = Lanes::splat(1.0);
        for (r, run) in self.runs.iter().enumerate() {
            let end = self.runs.get(r + 1).map_or(n, |next| next.start);
            let range = run.start..end;
            let [w0, w1, w2] = &mut weights;
            let (w0, w1, w2) = (
                &mut w0.as_flat_mut()[range.clone()],
                &mut w1.as_flat_mut()[range.clone()],
                &mut w2.as_flat_mut()[range.clone()],
            );
            let sums = &mut over_w.as_flat_mut()[range.clone()];
            // Interpolate; the primitive's last vertex supplies `flat` ones.
            let provoking = match run.source {
                // Meshes of small triangles: few fragments, so by fragment.
                Source::Triangle(t) if range.len() <= 2 => {
                    let tri = &self.tris[t as usize];
                    let [a, b, c] = tri.v.map(|v| self.verts.vary(v as usize));
                    for l in 0..range.len() {
                        let w = [w0[l] * tri.iw[0], w1[l] * tri.iw[1], w2[l] * tri.iw[2]];
                        let s = w[0] + w[1] + w[2];
                        let s = if s.abs() < 1e-30 { 1e-30 } else { s };
                        let w = w.map(|w| w / s);
                        sums[l] = s;
                        for (i, reg) in &program.smooth {
                            let v = a[*i] * w[0] + b[*i] * w[1] + c[*i] * w[2];
                            self.machine.regs[*reg as usize].set(range.start + l, v);
                        }
                    }
                    tri.provoking as usize
                }
                Source::Triangle(t) => {
                    let tri = &self.tris[t as usize];
                    for (((w0, w1), w2), sum) in w0
                        .iter_mut()
                        .zip(w1.iter_mut())
                        .zip(w2.iter_mut())
                        .zip(sums.iter_mut())
                    {
                        let (a, b, c) = (*w0 * tri.iw[0], *w1 * tri.iw[1], *w2 * tri.iw[2]);
                        let s = a + b + c;
                        let s = if s.abs() < 1e-30 { 1e-30 } else { s };
                        (*w0, *w1, *w2, *sum) = (a / s, b / s, c / s, s);
                    }
                    let [a, b, c] = tri.v.map(|v| self.verts.vary(v as usize));
                    for (i, reg) in &program.smooth {
                        let out = self.machine.regs[*reg as usize].as_flat_mut();
                        let (a, b, c) = (a[*i], b[*i], c[*i]);
                        for (((o, w0), w1), w2) in out[range.clone()]
                            .iter_mut()
                            .zip(w0.iter())
                            .zip(w1.iter())
                            .zip(w2.iter())
                        {
                            *o = a * w0 + b * w1 + c * w2;
                        }
                    }
                    tri.provoking as usize
                }
                Source::Line(a, b, provoking) => {
                    for ((w0, w1), sum) in w0.iter().zip(w1.iter()).zip(sums.iter_mut()) {
                        *sum = w0 + w1;
                    }
                    let (from, to) = (self.verts.vary(a), self.verts.vary(b));
                    for (i, reg) in &program.smooth {
                        let out = self.machine.regs[*reg as usize].as_flat_mut();
                        let (a, b) = (from[*i], to[*i]);
                        for (((o, w0), w1), sum) in out[range.clone()]
                            .iter_mut()
                            .zip(w0.iter())
                            .zip(w1.iter())
                            .zip(sums.iter())
                        {
                            *o = (a * w0 + b * w1) / sum;
                        }
                    }
                    provoking
                }
                Source::Point(v) => {
                    sums.fill(1.0 / self.verts.clip[v][3]);
                    let vary = self.verts.vary(v);
                    for (i, reg) in &program.smooth {
                        let out = self.machine.regs[*reg as usize].as_flat_mut();
                        out[range.clone()].fill(vary[*i]);
                    }
                    v
                }
            };
            let flats = self.verts.vary(provoking);
            for (i, reg) in &program.flat {
                self.machine.regs[*reg as usize].as_flat_mut()[range.clone()].fill(flats[*i]);
            }
        }
        for (input, reg) in &program.fs.inputs {
            let out = &mut self.machine.regs[*reg as usize];
            match input {
                Input::FragCoord(0) => {
                    for (o, x) in out.as_flat_mut().iter_mut().zip(&self.x) {
                        *o = (*x as f32 + 0.5) / self.ctx.scale_x;
                    }
                }
                Input::FragCoord(1) => {
                    for (o, y) in out.as_flat_mut().iter_mut().zip(&self.y) {
                        *o = (*y as f32 + 0.5) / self.ctx.scale_y;
                    }
                }
                Input::FragCoord(2) => *out = self.depth,
                Input::FragCoord(_) => *out = over_w,
                Input::PointCoord(k) => {
                    *out = Lanes::ZERO;
                    for (r, run) in self.runs.iter().enumerate() {
                        let end = self.runs.get(r + 1).map_or(n, |next| next.start);
                        if let Source::Point(_) = run.source {
                            let from = &self.bary[usize::from(*k)];
                            out.as_flat_mut()[run.start..end]
                                .copy_from_slice(&from.as_flat()[run.start..end]);
                        }
                    }
                }
                Input::FrontFacing => {
                    for l in 0..N {
                        out.set(l, (self.front >> l & 1) as f32);
                    }
                }
                Input::Varying(_) | Input::Attrib(..) | Input::VertexId | Input::InstanceId => {}
            }
        }
    }

    /// Late tests and depth, stencil and colour writes for the lanes of
    /// `alive`, in order.
    fn finish(&mut self, band: &mut Band<'_>, alive: Mask) {
        let state = self.ctx.state;
        let mut write = alive;
        // Lines can hit a pixel twice, different primitives can too.
        let distinct = self.runs.len() == 1 && !matches!(self.runs[0].source, Source::Line(..));
        let writes_depth = state.depth_test && state.depth_mask;
        if self.ctx.early && !self.ctx.stencil_writes && (distinct || !writes_depth) {
            // Nothing in this batch can have changed the early results.
            if writes_depth && let Some(d) = band.depth.as_deref_mut() {
                for l in bits(alive) {
                    d[self.at[l] as usize] = self.depth.get(l);
                }
            }
        } else if state.depth_test || state.stencil_test {
            let shader_depth = self
                .ctx
                .program
                .fs
                .depth
                .map(|d| d.map(|r| *self.machine.reg(r)));
            for l in bits(alive) {
                let i = self.at[l] as usize;
                let front = self.front >> l & 1 != 0;
                let depth = match &shader_depth {
                    Some([d, written]) if written.get(l) != 0.0 => d.get(l).clamp(0.0, 1.0),
                    _ => self.depth.get(l),
                };
                let test = depth_stencil_test(state, band, i, depth, front);
                apply_stencil(state, band, i, front, test);
                if test != Test::Pass {
                    write &= !(1 << l);
                } else if state.depth_test
                    && state.depth_mask
                    && let Some(d) = band.depth.as_deref_mut().and_then(|d| d.get_mut(i))
                {
                    *d = depth;
                }
            }
        }
        self.samples += u64::from(write.count_ones());
        if write == 0 {
            return;
        }
        for (loc, regs) in &self.ctx.program.fs.colors {
            let Some(Some((data, format))) = band.colors.get_mut(*loc as usize) else {
                continue;
            };
            let src = regs.map(|r| *self.machine.reg(r));
            write_colors(state, data, *format, &self.at, write, src, distinct);
        }
    }

    /// Add the pixels of a line, stepping along its longer axis.
    fn line(&mut self, band: &mut Band<'_>, s: &Segment) {
        if self.multi.is_some() {
            self.line_samples(band, s);
            return;
        }
        let (bx0, by0, bx1, by1) = self.ctx.bounds;
        let source = Source::Line(s.a, s.b, s.provoking);
        let (dx, dy) = (s.to[0] - s.from[0], s.to[1] - s.from[1]);
        let steps = dx.abs().max(dy.abs()).ceil().clamp(1.0, 65_536.0) as i32;
        self.begin(band, source);
        for i in 0..steps {
            let t = (i as f32 + 0.5) / steps as f32;
            let x = (s.from[0] + dx * t).floor() as i32;
            let y = (s.from[1] + dy * t).floor() as i32;
            if x < bx0 || y < by0 || x > bx1 || y > by1 || !band.contains_row(y) {
                continue;
            }
            let depth = (s.z[0] + (s.z[1] - s.z[0]) * t).clamp(0.0, 1.0);
            let (wa, wb) = (s.iw[0] * (1.0 - t), s.iw[1] * t);
            if (wa + wb).abs() < 1e-30 {
                continue;
            }
            self.single(band, source, [x, y], depth, [wa, wb, 0.0]);
        }
    }

    /// Add the square of a point.
    fn point(&mut self, band: &mut Band<'_>, v: usize) {
        let clip = self.verts.clip[v];
        if clip[2] < -clip[3] || clip[2] > clip[3] {
            return;
        }
        let Some((center, depth, _)) = self.ctx.project(clip) else {
            return;
        };
        let size = (self.verts.point_size[v] * self.ctx.scale_y).clamp(1.0, 1024.0);
        if !size.is_finite() {
            return;
        }
        let half = size * 0.5;
        let left = center[0] - half;
        let bottom = center[1] - half;
        if self.multi.is_some() {
            self.point_samples(band, v, [left, bottom], size, depth);
            return;
        }
        let (bx0, by0, bx1, by1) = self.ctx.bounds;
        let x0 = (left.round() as i32).max(bx0);
        let y0 = (bottom.round() as i32).max(by0);
        let x1 = ((left + size).round() as i32 - 1).min(bx1);
        let y1 = ((bottom + size).round() as i32 - 1).min(by1);
        let source = Source::Point(v);
        self.begin(band, source);
        for y in y0.max(band.first_row)..=y1.min(band.first_row + band.rows - 1) {
            for x in x0..=x1 {
                // gl_PointCoord: origin at the top-left of the point.
                let coord = [
                    (x as f32 + 0.5 - left) / size,
                    1.0 - (y as f32 + 0.5 - bottom) / size,
                    0.0,
                ];
                self.single(band, source, [x, y], depth, coord);
            }
        }
    }

    /// Add one front-facing fragment of a line or point.
    fn single(
        &mut self,
        band: &mut Band<'_>,
        source: Source,
        [x, y]: [i32; 2],
        depth: f32,
        bary: [f32; 3],
    ) {
        let at = band.index(x, y);
        if !self.early_test(band, at, depth, true) {
            return;
        }
        self.push(x, y, at, depth, bary, true, true);
        if self.n == N || !self.ctx.reorders {
            self.flush(band);
            self.begin(band, source);
        }
    }
}

/// A clipped line in window coordinates.
struct Segment {
    a: usize,
    b: usize,
    /// The unclipped second vertex.
    provoking: usize,
    from: [f32; 2],
    to: [f32; 2],
    z: [f32; 2],
    iw: [f32; 2],
}

/// Clip a line's end points against the near/far planes and project them.
fn clip_line(ctx: &FragCtx<'_>, verts: &mut Vertices, a: usize, b: usize) -> Option<Segment> {
    let provoking = b;
    let (mut a, mut b) = (a, b);
    for sign in [1.0f32, -1.0] {
        let distance = |v: usize| sign * verts.clip[v][2] + verts.clip[v][3];
        let (da, db) = (distance(a), distance(b));
        if da < 0.0 && db < 0.0 {
            return None;
        }
        if da < 0.0 || db < 0.0 {
            let cut = verts.lerp(a, b, da / (da - db));
            if da < 0.0 {
                a = cut;
            } else {
                b = cut;
            }
        }
    }
    let (from, za, iwa) = ctx.project(verts.clip[a])?;
    let (to, zb, iwb) = ctx.project(verts.clip[b])?;
    Some(Segment {
        a,
        b,
        provoking,
        from,
        to,
        z: [za, zb],
        iw: [iwa, iwb],
    })
}

impl TriGeom {
    fn new(tri: &Triangle) -> TriGeom {
        let p = tri.p.map(|p| p.map(i64::from));
        // Edge i is opposite vertex i: (p1,p2), (p2,p0), (p0,p1).
        let edges = [(1, 2), (2, 0), (0, 1)];
        let mut geom = TriGeom {
            p,
            inv_area: 1.0 / edge_fx(p[0], p[1], p[2]) as f64,
            step: [0.0; 3],
            owns: edges.map(|(a, b): (usize, usize)| owns_edge(p[a], p[b])),
            z: tri.z,
            front: tri.front,
            min_x: tri.x[0].into(),
            max_x: tri.x[1].into(),
            offset: tri.offset,
        };
        geom.step = geom.edge_steps().map(|s| s as f64);
        geom
    }
    /// Edge function values at the centre of pixel `(x, y)` (exact: they
    /// stay below 2⁵³).
    fn edges(&self, x: i32, y: i32) -> [f64; 3] {
        let half = (SUBPIXEL / 2.0) as i64;
        let p = [
            i64::from(x) * SUBPIXEL as i64 + half,
            i64::from(y) * SUBPIXEL as i64 + half,
        ];
        [
            edge_fx(self.p[1], self.p[2], p) as f64,
            edge_fx(self.p[2], self.p[0], p) as f64,
            edge_fx(self.p[0], self.p[1], p) as f64,
        ]
    }

    /// Change of the edge functions per pixel to the right.
    fn edge_steps(&self) -> [i64; 3] {
        [(1, 2), (2, 0), (0, 1)]
            .map(|(a, b): (usize, usize)| -(self.p[b][1] - self.p[a][1]) * SUBPIXEL as i64)
    }

    /// Barycentrics `dx` pixels right of where the edge values are `edges`.
    #[inline]
    fn bary(&self, edges: [f64; 3], dx: f64) -> [f32; 3] {
        let at = |k: usize| ((edges[k] + self.step[k] * dx) * self.inv_area) as f32;
        [at(0), at(1), at(2)]
    }

    /// First and last covered pixel of row `y` (empty: first > last).
    fn span(&self, y: i32) -> (i32, i32) {
        self.span_from(self.edges(self.min_x, y))
    }

    /// [`Self::span`] of points one pixel apart, given the edge functions at
    /// the one in column `min_x`.
    #[inline]
    fn span_from(&self, start: [f64; 3]) -> (i32, i32) {
        let (mut from, mut to) = (i64::from(self.min_x), i64::from(self.max_x));
        if to - from < 4 {
            // Fewer pixels than divisions.
            let inside = |x: &i32| {
                let dx = f64::from(x - self.min_x);
                let each = |k: usize| start[k] + self.step[k] * dx >= f64::from(!self.owns[k]);
                each(0) && each(1) && each(2)
            };
            let mut columns = self.min_x..=self.max_x;
            let Some(from) = columns.find(inside) else {
                return (0, -1);
            };
            return (from, from + columns.take_while(inside).count() as i32);
        }
        let steps = self.edge_steps();
        for k in 0..3 {
            // Pixels exactly on an edge belong to one of its triangles.
            let value = start[k] as i64 - i64::from(!self.owns[k]);
            match steps[k] {
                0 if value < 0 => return (0, -1),
                0 => {}
                s if s > 0 => {
                    if value < 0 {
                        from = from.max(i64::from(self.min_x) + (-value + s - 1) / s);
                    }
                }
                s => {
                    if value < 0 {
                        return (0, -1);
                    }
                    to = to.min(i64::from(self.min_x) + value / -s);
                }
            }
        }
        (from as i32, to as i32)
    }
}

#[inline]
fn frag_depth(geom: &TriGeom, b: [f32; 3]) -> f32 {
    (b[0] * geom.z[0] + b[1] * geom.z[1] + b[2] * geom.z[2] + geom.offset).clamp(0.0, 1.0)
}
