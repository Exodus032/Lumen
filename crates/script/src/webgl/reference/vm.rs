//! The scalar shader interpreter the renderer used before the lane compiler
//! ([`super::super::exec`]): one invocation at a time over an `f32` operand
//! stack, fragments with derivatives as 2×2 quads in lockstep
//! ([`run_quad`]). It defines the semantics the compiled path is compared
//! against.

use super::super::tex::{Dim, Sampler, cube_face, f16_to_f32, f32_to_f16};
use super::super::vm::{
    Base, BinOp, Builtin, BuiltinFn, Compiled, Instr, SamplerKind, SamplerRet, Stage, TexCall,
    TexOp, Ty, UnOp,
};

fn int(slot: f32) -> i32 {
    slot.to_bits() as i32
}

fn slot(v: i32) -> f32 {
    f32::from_bits(v as u32)
}

/// Slot offset and length of element `index` (clamped) of an array, matrix
/// column or vector component.
fn element_range(ty: Ty, index: i32) -> (usize, usize) {
    if ty.is_array() {
        let per = ty.elem().slots();
        let e = index.clamp(0, ty.array as i32 - 1) as usize;
        (e * per, per)
    } else if ty.base.is_matrix() {
        let (cols, rows) = ty.base.mat_dims();
        let c = index.clamp(0, cols as i32 - 1) as usize;
        (c * rows, rows)
    } else {
        (index.clamp(0, ty.slots() as i32 - 1) as usize, 1)
    }
}

/// Push `src[at..at + n]`, zero-padded where it runs past `src`.
#[inline]
fn push_range(stack: &mut Vec<f32>, src: &[f32], at: usize, n: usize) {
    let end = (at + n).min(src.len());
    if at < end {
        stack.extend_from_slice(&src[at..end]);
        stack.resize(stack.len() + n - (end - at), 0.0);
    } else {
        stack.resize(stack.len() + n, 0.0);
    }
}

/// Pop the top `n` stack slots into `dst[at..at + n]` (dropped when out of
/// range).
#[inline]
fn pop_into(stack: &mut Vec<f32>, dst: &mut [f32], at: usize, n: usize) {
    let len = stack.len();
    let n = n.min(len);
    if let Some(d) = dst.get_mut(at..at + n) {
        d.copy_from_slice(&stack[len - n..]);
    }
    stack.truncate(len - n);
}

/// Inputs the rasterizer supplies to a fragment shader invocation.
#[derive(Clone, Copy, Default)]
pub struct FragInputs {
    pub coord: [f32; 4],
    pub point_coord: [f32; 2],
    pub front_facing: bool,
}

pub struct VmOutput {
    pub position: [f32; 4],
    pub point_size: f32,
    pub discarded: bool,
}

#[derive(Clone, Copy)]
struct Frame {
    func: u32,
    pc: u32,
    base: u32,
}

/// Everything an invocation needs.
pub struct Vm<'a> {
    pub compiled: &'a Compiled,
    pub uniforms: &'a [f32],
    /// Shader-uniform-offset → program-uniform-offset.
    pub uniform_map: &'a [u32],
    pub consts: &'a [f32],
    pub attrib_map: &'a [u32],
    /// Sampler per texture unit and dimension: `unit * 4 + Dim::index()`.
    pub samplers: &'a [Option<Sampler<'a>>],
    /// Attribute values of the vertex being shaded, per location.
    pub attribs: Vec<[f32; 4]>,
    /// Varyings written by the vertex shader / read by the fragment shader.
    pub varyings_in: Vec<f32>,
    pub varyings_out: Vec<f32>,
    pub frag: FragInputs,
    pub vertex_id: i32,
    pub instance_id: i32,
    pub draw_id: i32,
    globals: Vec<f32>,
    stack: Vec<f32>,
    frame: Vec<f32>,
    frame_base: u32,
    steps: u32,
    position: [f32; 4],
    point_size: f32,
    color: [f32; 4],
    frag_depth: Option<f32>,
    discarded: bool,
    // Lockstep (quad) execution state.
    calls: Vec<Frame>,
    done: bool,
    /// Derivatives of the current instruction's operand (dx, dy), supplied
    /// by the quad driver.
    grad: Option<[[f32; 4]; 2]>,
    /// Internal pixels per window pixel (derivatives are per window pixel).
    pub grad_scale: [f32; 2],
}

const STEP_LIMIT: u32 = 4_000_000;

enum Flow {
    Next,
    Jump(u32),
    Call(u32),
    Return,
    Discard,
}

impl<'a> Vm<'a> {
    pub fn new(
        compiled: &'a Compiled,
        uniforms: &'a [f32],
        uniform_map: &'a [u32],
        consts: &'a [f32],
        attrib_map: &'a [u32],
        samplers: &'a [Option<Sampler<'a>>],
    ) -> Vm<'a> {
        Vm {
            compiled,
            uniforms,
            uniform_map,
            consts,
            attrib_map,
            samplers,
            attribs: vec![[0.0, 0.0, 0.0, 1.0]; 16],
            varyings_in: vec![0.0; compiled.varying_slots as usize],
            varyings_out: vec![0.0; compiled.varying_slots as usize],
            frag: FragInputs::default(),
            vertex_id: 0,
            instance_id: 0,
            draw_id: 0,
            globals: vec![0.0; compiled.global_slots as usize],
            stack: Vec::with_capacity(64),
            frame: Vec::new(),
            frame_base: 0,
            steps: 0,
            position: [0.0, 0.0, 0.0, 1.0],
            point_size: 1.0,
            color: [0.0, 0.0, 0.0, 0.0],
            frag_depth: None,
            discarded: false,
            calls: Vec::new(),
            done: true,
            grad: None,
            grad_scale: [1.0, 1.0],
        }
    }

    fn reset(&mut self) {
        let entry = self.compiled.entry;
        let locals = self.compiled.funcs[entry].locals as usize;
        self.stack.clear();
        self.frame.clear();
        self.frame.resize(locals, 0.0);
        self.frame_base = 0;
        self.steps = 0;
        self.position = [0.0, 0.0, 0.0, 1.0];
        self.point_size = 1.0;
        self.color = [0.0, 0.0, 0.0, 0.0];
        self.frag_depth = None;
        self.discarded = false;
        self.grad = None;
        self.varyings_out.fill(0.0);
        self.globals.fill(0.0);
    }

    pub fn run(&mut self) -> VmOutput {
        self.reset();
        let entry = self.compiled.entry;
        self.exec(entry as u32);
        self.output()
    }

    fn output(&self) -> VmOutput {
        VmOutput {
            position: self.position,
            point_size: self.point_size,
            discarded: self.discarded,
        }
    }

    /// Fragment output at `location` (`gl_FragColor` is location 0).
    pub fn frag_color(&self, location: u32) -> Option<[f32; 4]> {
        if self.compiled.frag_outputs.is_empty() {
            return (location == 0).then_some(self.color);
        }
        for (_, out) in &self.compiled.frag_outputs {
            if location >= out.location && location < out.location + out.count {
                let n = out.comps as usize;
                let at = out.off as usize + (location - out.location) as usize * n;
                let opaque = if out.scalar == Base::Float {
                    1.0
                } else {
                    slot(1)
                };
                let mut v = [0.0, 0.0, 0.0, opaque];
                if let Some(src) = self.globals.get(at..at + n) {
                    v[..n].copy_from_slice(src);
                }
                return Some(v);
            }
        }
        None
    }

    /// `gl_FragDepth` when the shader wrote it.
    pub fn frag_depth(&self) -> Option<f32> {
        self.frag_depth
    }

    pub fn discarded(&self) -> bool {
        self.discarded
    }

    fn pop_dyn(&mut self, n: usize) -> [f32; 16] {
        let mut out = [0.0f32; 16];
        let len = self.stack.len();
        let n = n.min(16).min(len);
        out[..n].copy_from_slice(&self.stack[len - n..]);
        self.stack.truncate(len - n);
        out
    }

    /// Pop `n` slots without the 16-slot fast-path limit (structs).
    fn pop_slots(&mut self, n: usize) -> Vec<f32> {
        let len = self.stack.len();
        let n = n.min(len);
        let out = self.stack[len - n..].to_vec();
        self.stack.truncate(len - n);
        out
    }

    /// Bind the arguments of `func` (on the stack) into a new frame.
    fn enter(&mut self, func: u32, params: &[Ty]) -> u32 {
        let callee = &self.compiled.funcs[func as usize];
        let base = self.frame.len() as u32;
        self.frame
            .resize(base as usize + callee.locals as usize, 0.0);
        for (i, ty) in params.iter().enumerate().rev() {
            let off = callee.param_offsets.get(i).copied().unwrap_or(0) as usize;
            pop_into(
                &mut self.stack,
                &mut self.frame,
                base as usize + off,
                ty.slots(),
            );
        }
        base
    }

    fn exec(&mut self, func: u32) {
        let compiled = self.compiled;
        let f = &compiled.funcs[func as usize];
        let mut pc = 0usize;
        loop {
            self.steps += 1;
            if self.steps > STEP_LIMIT {
                return;
            }
            let Some(instr) = f.instrs.get(pc) else {
                return;
            };
            pc += 1;
            match self.op(instr) {
                Flow::Next => {}
                Flow::Jump(to) => pc = to as usize,
                Flow::Call(callee) => {
                    let Instr::CallUser { params, .. } = instr else {
                        continue;
                    };
                    let base = self.enter(callee, params);
                    let saved_base = self.frame_base;
                    let saved_steps = self.steps;
                    self.steps = 0;
                    self.frame_base = base;
                    self.exec(callee);
                    self.frame_base = saved_base;
                    self.steps = saved_steps;
                    self.frame.truncate(base as usize);
                    if self.discarded {
                        return;
                    }
                }
                Flow::Return => return,
                Flow::Discard => {
                    self.discarded = true;
                    return;
                }
            }
        }
    }

    // --- lockstep execution -------------------------------------------------

    fn start(&mut self) {
        self.reset();
        self.calls.clear();
        self.calls.push(Frame {
            func: self.compiled.entry as u32,
            pc: 0,
            base: 0,
        });
        self.done = false;
    }

    /// (call depth, function, pc) of the next instruction.
    fn key(&self) -> Option<(usize, u32, u32)> {
        if self.done {
            return None;
        }
        let top = self.calls.last()?;
        Some((self.calls.len(), top.func, top.pc))
    }

    fn current(&self) -> Option<&'a Instr> {
        let compiled = self.compiled;
        let top = self.calls.last()?;
        compiled.funcs[top.func as usize]
            .instrs
            .get(top.pc as usize)
    }

    fn step(&mut self) {
        self.steps += 1;
        let Some(top) = self.calls.last().copied() else {
            self.done = true;
            return;
        };
        if self.steps > STEP_LIMIT {
            self.done = true;
            return;
        }
        let Some(instr) = self.current() else {
            self.finish_call(top);
            return;
        };
        self.frame_base = top.base;
        if let Some(t) = self.calls.last_mut() {
            t.pc += 1;
        }
        match self.op(instr) {
            Flow::Next => {}
            Flow::Jump(to) => {
                if let Some(t) = self.calls.last_mut() {
                    t.pc = to;
                }
            }
            Flow::Call(callee) => {
                let Instr::CallUser { params, .. } = instr else {
                    return;
                };
                let base = self.enter(callee, params);
                self.calls.push(Frame {
                    func: callee,
                    pc: 0,
                    base,
                });
            }
            Flow::Return => self.finish_call(top),
            Flow::Discard => {
                self.discarded = true;
                self.done = true;
            }
        }
        self.grad = None;
    }

    fn finish_call(&mut self, top: Frame) {
        self.calls.pop();
        match self.calls.last() {
            Some(caller) => {
                self.frame.truncate(top.base as usize);
                self.frame_base = caller.base;
            }
            None => self.done = true,
        }
    }

    /// Execute one non-control-flow instruction (or report the control
    /// flow it asks for).
    #[inline]
    fn op(&mut self, instr: &Instr) -> Flow {
        match instr {
            Instr::PushF(v) => self.stack.push(*v),
            Instr::PushI(v) => self.stack.push(slot(*v)),
            Instr::PushB(v) => self.stack.push(if *v { 1.0 } else { 0.0 }),
            Instr::LoadLocal { off, ty } => {
                let at = self.frame_base as usize + *off as usize;
                push_range(&mut self.stack, &self.frame, at, ty.slots());
            }
            Instr::StoreLocal { off, ty } => {
                let at = self.frame_base as usize + *off as usize;
                pop_into(&mut self.stack, &mut self.frame, at, ty.slots());
            }
            Instr::LoadUniform { slot, ty } => {
                let base = self.uniform_map.get(*slot as usize).copied().unwrap_or(0) as usize;
                push_range(&mut self.stack, self.uniforms, base, ty.slots());
            }
            Instr::LoadConst { off, ty } => {
                push_range(&mut self.stack, self.consts, *off as usize, ty.slots());
            }
            Instr::LoadAttrib { index, ty } => {
                let loc = self.attrib_map.get(*index as usize).copied().unwrap_or(0) as usize;
                let (cols, rows) = ty.base.mat_dims();
                if cols > 0 {
                    for c in 0..cols {
                        let value = self.attribs.get(loc + c).copied().unwrap_or_default();
                        self.stack.extend_from_slice(&value[..rows]);
                    }
                } else {
                    let n = ty.slots().min(4);
                    let value = self.attribs.get(loc).copied().unwrap_or_default();
                    self.stack.extend_from_slice(&value[..n]);
                }
            }
            Instr::LoadVarying { off, ty } => {
                // A vertex shader reads back what it wrote to its outputs.
                let src = if self.compiled.stage == Stage::Vertex {
                    &self.varyings_out
                } else {
                    &self.varyings_in
                };
                push_range(&mut self.stack, src, *off as usize, ty.slots());
            }
            Instr::StoreVarying { off, ty } => {
                pop_into(
                    &mut self.stack,
                    &mut self.varyings_out,
                    *off as usize,
                    ty.slots(),
                );
            }
            Instr::LoadGlobal { off, ty } => {
                push_range(&mut self.stack, &self.globals, *off as usize, ty.slots());
            }
            Instr::StoreGlobal { off, ty } => {
                pop_into(
                    &mut self.stack,
                    &mut self.globals,
                    *off as usize,
                    ty.slots(),
                );
            }
            Instr::LoadBuiltin(b) => self.load_builtin(*b),
            Instr::StoreBuiltin(b) => self.store_builtin(*b),
            Instr::Bin { op, lhs, rhs, out } => self.bin(*op, *lhs, *rhs, *out),
            Instr::Un { op, ty, out } => self.un(*op, *ty, *out),
            Instr::Convert { from, to } => self.convert(*from, *to),
            Instr::Swizzle { src, out, mask } => {
                let n = src.slots();
                let len = self.stack.len();
                let start = len.saturating_sub(n);
                let m = out.slots().min(4);
                let mut res = [0.0f32; 4];
                for i in 0..m {
                    res[i] = self
                        .stack
                        .get(start + mask[i] as usize)
                        .copied()
                        .unwrap_or(0.0);
                }
                self.stack.truncate(start);
                self.stack.extend_from_slice(&res[..m]);
            }
            Instr::Index { src, out } => {
                // In place: arrays and matrices can exceed 16 slots
                // (three.js light arrays).
                let index = int(self.stack.pop().unwrap_or(0.0));
                let len = self.stack.len();
                let n = src.slots().min(len);
                let start = len - n;
                let (at, m) = element_range(*src, index);
                if at + m <= n {
                    self.stack.copy_within(start + at..start + at + m, start);
                    self.stack.truncate(start + m);
                } else {
                    self.stack.truncate(start);
                }
                self.stack.resize(start + out.slots(), 0.0);
            }
            Instr::SwizzleSet { base, rhs, mask } => {
                let r = self.pop_dyn(rhs.slots());
                let n = base.slots();
                let v = self.pop_dyn(n);
                let mut res = [0.0f32; 16];
                res[..n].copy_from_slice(&v[..n]);
                for (i, slot) in mask.iter().enumerate() {
                    if (*slot as usize) < n {
                        res[*slot as usize] = r[i];
                    }
                }
                self.stack.extend_from_slice(&res[..n]);
            }
            Instr::IndexSet { base, val } => {
                // Stack: base (n), index, value (r) → updated base.
                let len = self.stack.len();
                let r = val.slots();
                let n = base.slots();
                if len < n + 1 + r {
                    self.stack.clear();
                    return Flow::Next;
                }
                let value_at = len - r;
                let index = int(self.stack[value_at - 1]);
                let base_at = value_at - 1 - n;
                let (at, m) = element_range(*base, index);
                if at + m <= n {
                    let m = m.min(r);
                    self.stack.copy_within(value_at..value_at + m, base_at + at);
                }
                self.stack.truncate(base_at + n);
            }
            Instr::Extract { off, total, ty } => {
                // Keep slots `off..off + m` of the top `total`, in place.
                let len = self.stack.len();
                let total = (*total as usize).min(len);
                let start = len - total;
                let m = ty.slots();
                let at = *off as usize;
                if at + m <= total {
                    self.stack.copy_within(start + at..start + at + m, start);
                    self.stack.truncate(start + m);
                } else {
                    self.stack.truncate(start);
                    self.stack.resize(start + m, 0.0);
                }
            }
            Instr::Dup(n) => {
                let n = *n as usize;
                let len = self.stack.len();
                if len >= n {
                    self.stack.extend_from_within(len - n..);
                }
            }
            Instr::Insert { off, total, val } => {
                // The value (top) overwrites slots `off..` of the base
                // (the `total` slots below it).
                let len = self.stack.len();
                let n = val.slots().min(len);
                let value_at = len - n;
                let total = *total as usize;
                let at = *off as usize;
                if total <= value_at && at + n <= total {
                    self.stack.copy_within(value_at..len, value_at - total + at);
                }
                self.stack.truncate(value_at);
            }
            Instr::Construct { ty, args } => self.construct(*ty, args),
            Instr::CallBuiltin { f, ret, args } => self.call_builtin(*f, *ret, args),
            Instr::CallUser { func, .. } => return Flow::Call(*func),
            Instr::Pop(n) => {
                let len = self.stack.len();
                self.stack.truncate(len.saturating_sub(*n as usize));
            }
            Instr::Jump(to) => return Flow::Jump(*to),
            Instr::JumpIfFalse(to) => {
                if self.stack.pop().unwrap_or(0.0) == 0.0 {
                    return Flow::Jump(*to);
                }
            }
            Instr::JumpIfTrue(to) => {
                if self.stack.pop().unwrap_or(0.0) != 0.0 {
                    return Flow::Jump(*to);
                }
            }
            Instr::Return(_) => return Flow::Return,
            Instr::Discard => return Flow::Discard,
        }
        Flow::Next
    }

    fn load_builtin(&mut self, b: Builtin) {
        match b {
            Builtin::Position => self.stack.extend_from_slice(&self.position),
            Builtin::PointSize => self.stack.push(self.point_size),
            Builtin::FragColor | Builtin::FragData0 => self.stack.extend_from_slice(&self.color),
            Builtin::FragCoord => self.stack.extend_from_slice(&self.frag.coord),
            Builtin::PointCoord => self.stack.extend_from_slice(&self.frag.point_coord),
            Builtin::FrontFacing => self
                .stack
                .push(if self.frag.front_facing { 1.0 } else { 0.0 }),
            Builtin::VertexID => self.stack.push(slot(self.vertex_id)),
            Builtin::InstanceID => self.stack.push(slot(self.instance_id)),
            Builtin::DrawID => self.stack.push(slot(self.draw_id)),
            Builtin::FragDepth => {
                let d = self.frag_depth.unwrap_or(self.frag.coord[2]);
                self.stack.push(d);
            }
        }
    }

    fn store_builtin(&mut self, b: Builtin) {
        match b {
            Builtin::Position => {
                let v = self.pop_dyn(4);
                self.position.copy_from_slice(&v[..4]);
            }
            Builtin::PointSize => self.point_size = self.stack.pop().unwrap_or(1.0).max(0.0),
            Builtin::FragColor | Builtin::FragData0 => {
                let v = self.pop_dyn(4);
                self.color.copy_from_slice(&v[..4]);
            }
            Builtin::FragDepth => {
                self.frag_depth = Some(self.stack.pop().unwrap_or(0.0));
            }
            Builtin::FragCoord
            | Builtin::PointCoord
            | Builtin::FrontFacing
            | Builtin::VertexID
            | Builtin::InstanceID
            | Builtin::DrawID => {
                let _ = self.pop_dyn(1);
            }
        }
    }

    fn convert(&mut self, from: Ty, to: Ty) {
        let n = from.slots();
        let v = self.pop_dyn(n);
        let m = to.slots();
        let mut res = [0.0f32; 16];
        for i in 0..m.min(n) {
            res[i] = convert_scalar(v[i], from.base.scalar(), to.base.scalar());
        }
        self.stack.extend_from_slice(&res[..m]);
    }

    fn bin(&mut self, op: BinOp, lhs: Ty, rhs: Ty, out: Ty) {
        if out.base.is_matrix()
            || (op == BinOp::Mul
                && out.base.is_vector()
                && (lhs.base.is_matrix() || rhs.base.is_matrix()))
        {
            self.bin_matrix(op, lhs, rhs, out);
            return;
        }
        if out.base == Base::Bool
            && matches!(op, BinOp::Equal | BinOp::NotEqual)
            && (lhs.slots() > 1 || rhs.slots() > 1)
        {
            // Vector, matrix, struct or array equality.
            let n = lhs.slots().max(rhs.slots());
            let len = self.stack.len();
            let (a_at, b_at) = (
                len.saturating_sub(lhs.slots() + rhs.slots()),
                len.saturating_sub(rhs.slots()),
            );
            let scalars = self.compiled.slot_scalars(lhs);
            let equal = (0..n).all(|i| {
                let at = |at: usize| self.stack.get(at + i).copied().unwrap_or(0.0);
                if matches!(scalars[i], Base::Int | Base::UInt) {
                    int(at(a_at)) == int(at(b_at))
                } else {
                    at(a_at) == at(b_at)
                }
            });
            self.stack.truncate(a_at);
            self.stack.push(if (op == BinOp::Equal) == equal {
                1.0
            } else {
                0.0
            });
            return;
        }
        let lhs_n = lhs.slots().max(1);
        let rhs_n = rhs.slots().max(1);
        let on = out.slots().max(1);
        let scalar = lhs.base.scalar();
        let len = self.stack.len();
        if lhs_n <= 4 && rhs_n <= 4 && on <= 4 && len >= lhs_n + rhs_n {
            // Read the operands in place (the common scalar/vector case).
            let a0 = len - lhs_n - rhs_n;
            let b0 = len - rhs_n;
            let mut res = [0.0f32; 4];
            for (i, slot) in res.iter_mut().enumerate().take(on) {
                let x = self.stack[a0 + if lhs_n == 1 { 0 } else { i.min(lhs_n - 1) }];
                let y = self.stack[b0 + if rhs_n == 1 { 0 } else { i.min(rhs_n - 1) }];
                *slot = scalar_bin(op, scalar, x, y);
            }
            self.stack.truncate(a0);
            self.stack.extend_from_slice(&res[..on]);
            return;
        }
        let b = self.pop_dyn(rhs_n);
        let a = self.pop_dyn(lhs_n);
        let mut res = [0.0f32; 16];
        for (i, slot) in res.iter_mut().enumerate().take(on) {
            let x = pick(&a, lhs_n, i);
            let y = pick(&b, rhs_n, i);
            *slot = scalar_bin(op, scalar, x, y);
        }
        self.stack.extend_from_slice(&res[..on]);
    }

    fn bin_matrix(&mut self, op: BinOp, lhs: Ty, rhs: Ty, out: Ty) {
        if op == BinOp::Mul && lhs.base.is_matrix() && rhs.base.is_matrix() {
            let (c1, r1) = lhs.base.mat_dims();
            let (c2, r2) = rhs.base.mat_dims();
            let b = self.pop_dyn(c2 * r2);
            let a = self.pop_dyn(c1 * r1);
            let mut res = [0.0f32; 16];
            for c in 0..c2 {
                for r in 0..r1 {
                    let mut sum = 0.0;
                    for k in 0..c1.min(r2) {
                        sum += a[k * r1 + r] * b[c * r2 + k];
                    }
                    res[c * r1 + r] = sum;
                }
            }
            self.stack.extend_from_slice(&res[..c2 * r1]);
            return;
        }
        if op == BinOp::Mul && lhs.base.is_matrix() && rhs.base.is_vector() {
            let (cols, rows) = lhs.base.mat_dims();
            let v = self.pop_dyn(rhs.slots());
            let m = self.pop_dyn(cols * rows);
            let mut res = [0.0f32; 4];
            for (r, slot) in res.iter_mut().enumerate().take(rows) {
                let mut sum = 0.0;
                for c in 0..cols {
                    sum += m[c * rows + r] * v[c];
                }
                *slot = sum;
            }
            self.stack.extend_from_slice(&res[..rows]);
            return;
        }
        if op == BinOp::Mul && lhs.base.is_vector() && rhs.base.is_matrix() {
            let (cols, rows) = rhs.base.mat_dims();
            let m = self.pop_dyn(cols * rows);
            let v = self.pop_dyn(lhs.slots());
            let mut res = [0.0f32; 4];
            for (c, slot) in res.iter_mut().enumerate().take(cols) {
                let mut sum = 0.0;
                for r in 0..rows {
                    sum += v[r] * m[c * rows + r];
                }
                *slot = sum;
            }
            self.stack.extend_from_slice(&res[..cols]);
            return;
        }
        // Component-wise (matrix +/- matrix, matrix * scalar, matrix / scalar).
        let on = out.slots();
        let b = self.pop_dyn(rhs.slots().max(1));
        let a = self.pop_dyn(lhs.slots().max(1));
        let mut res = [0.0f32; 16];
        for (i, slot) in res.iter_mut().enumerate().take(on) {
            let x = pick(&a, lhs.slots(), i);
            let y = pick(&b, rhs.slots(), i);
            *slot = scalar_bin(op, Base::Float, x, y);
        }
        self.stack.extend_from_slice(&res[..on]);
    }

    fn un(&mut self, op: UnOp, ty: Ty, out: Ty) {
        let n = ty.slots();
        let v = self.pop_dyn(n);
        let mut res = [0.0f32; 16];
        let on = out.slots();
        let scalar = ty.base.scalar();
        for i in 0..on {
            let x = v[i.min(n.saturating_sub(1))];
            res[i] = match op {
                UnOp::Neg => match scalar {
                    Base::Int | Base::UInt => slot(0i32.wrapping_sub(int(x))),
                    _ => -x,
                },
                UnOp::Not => {
                    if x == 0.0 {
                        1.0
                    } else {
                        0.0
                    }
                }
                UnOp::BitNot => f32::from_bits(x.to_bits() ^ u32::MAX),
            };
        }
        self.stack.extend_from_slice(&res[..on]);
    }

    fn construct(&mut self, ty: Ty, args: &[Ty]) {
        let total: usize = args.iter().map(|t| t.slots()).sum();
        if ty.base.is_struct() || ty.is_array() || ty.slots() > 16 || total > 16 {
            let all = self.pop_slots(total);
            let n = ty.slots();
            let mut res = vec![0.0f32; n];
            if all.len() == 1 && n > 1 {
                res.fill(all[0]);
            } else {
                let m = n.min(all.len());
                res[..m].copy_from_slice(&all[..m]);
            }
            self.stack.extend_from_slice(&res);
            return;
        }
        let mut all = self.pop_dyn(total);
        let from = args
            .iter()
            .flat_map(|t| std::iter::repeat_n(t.base.scalar(), t.slots()));
        for (v, from) in all.iter_mut().zip(from) {
            *v = convert_scalar(*v, from, ty.base.scalar());
        }
        let n = ty.slots();
        let mut res = [0.0f32; 16];
        if ty.base.is_matrix() {
            let (cols, rows) = ty.base.mat_dims();
            match args {
                [] => {
                    for c in 0..cols.min(rows) {
                        res[c * rows + c] = 1.0;
                    }
                }
                [arg] if arg.base.is_matrix() && arg.array == 0 => {
                    let (oc, or) = arg.base.mat_dims();
                    for c in 0..cols {
                        for r in 0..rows {
                            res[c * rows + r] = if r < or && c < oc {
                                all[c * or + r]
                            } else if r == c {
                                1.0
                            } else {
                                0.0
                            };
                        }
                    }
                }
                [arg] if arg.slots() == 1 => {
                    for c in 0..cols {
                        for r in 0..rows {
                            res[c * rows + r] = if r == c { all[0] } else { 0.0 };
                        }
                    }
                }
                _ => {
                    let m = n.min(all.len());
                    res[..m].copy_from_slice(&all[..m]);
                }
            }
            self.stack.extend_from_slice(&res[..n]);
            return;
        }
        if args.len() == 1 && args[0].slots() == 1 && n > 1 {
            res[..n].fill(all[0]);
        } else {
            let m = n.min(all.len());
            res[..m].copy_from_slice(&all[..m]);
        }
        self.stack.extend_from_slice(&res[..n]);
    }

    fn call_builtin(&mut self, f: BuiltinFn, ret: Ty, args: &[Ty]) {
        match f {
            BuiltinFn::MatrixCompMult => {
                let n = ret.slots();
                let b = self.pop_dyn(n);
                let a = self.pop_dyn(n);
                let mut r = [0.0f32; 16];
                for i in 0..n.min(16) {
                    r[i] = a[i] * b[i];
                }
                self.stack.extend_from_slice(&r[..n]);
                return;
            }
            BuiltinFn::Transpose => {
                let (cols, rows) = args[0].base.mat_dims();
                let m = self.pop_dyn(cols * rows);
                let mut r = [0.0f32; 16];
                for c in 0..cols {
                    for row in 0..rows {
                        r[row * cols + c] = m[c * rows + row];
                    }
                }
                self.stack.extend_from_slice(&r[..cols * rows]);
                return;
            }
            BuiltinFn::Determinant => {
                let n = args[0].base.mat_dims().0;
                let m = self.pop_dyn(n * n);
                self.stack.push(determinant(&m, n));
                return;
            }
            BuiltinFn::Inverse => {
                let n = args[0].base.mat_dims().0;
                let m = self.pop_dyn(n * n);
                let r = inverse(&m, n);
                self.stack.extend_from_slice(&r[..n * n]);
                return;
            }
            BuiltinFn::OuterProduct => {
                let rows = args[0].slots();
                let cols = args[1].slots();
                let r_vec = self.pop_dyn(cols);
                let c_vec = self.pop_dyn(rows);
                let mut m = [0.0f32; 16];
                for c in 0..cols {
                    for r in 0..rows {
                        m[c * rows + r] = c_vec[r] * r_vec[c];
                    }
                }
                self.stack.extend_from_slice(&m[..cols * rows]);
                return;
            }
            BuiltinFn::Tex(call) => {
                self.texture(call, ret, args);
                return;
            }
            _ => {}
        }
        // Pops all arguments; pushes the result.
        let total: usize = args.iter().map(|t| t.slots()).sum();
        let vals = self.pop_dyn(total.min(16));
        let mut at = 0usize;
        let mut arg = |i: usize| -> ([f32; 4], usize) {
            let ty = args.get(i).copied().unwrap_or(Ty::new(Base::Float));
            let n = ty.slots().min(4);
            let mut v = [0.0f32; 4];
            for (k, slot) in v.iter_mut().enumerate().take(n) {
                *slot = vals.get(at + k).copied().unwrap_or(0.0);
            }
            at += ty.slots();
            (v, n)
        };
        // Of the operands: `abs(ivec2)`, `lessThan(uvec2, uvec2)` ….
        let scalar = args.first().map_or(Base::Float, |t| t.base.scalar());
        let push1 = |vm: &mut Vm<'_>, r: [f32; 4], n: usize| {
            vm.stack.extend_from_slice(&r[..n.max(1)]);
        };
        match f {
            BuiltinFn::Sin
            | BuiltinFn::Cos
            | BuiltinFn::Tan
            | BuiltinFn::Asin
            | BuiltinFn::Acos
            | BuiltinFn::Atan
            | BuiltinFn::Sinh
            | BuiltinFn::Cosh
            | BuiltinFn::Tanh
            | BuiltinFn::Asinh
            | BuiltinFn::Acosh
            | BuiltinFn::Atanh
            | BuiltinFn::Exp
            | BuiltinFn::Log
            | BuiltinFn::Exp2
            | BuiltinFn::Log2
            | BuiltinFn::Sqrt
            | BuiltinFn::InverseSqrt
            | BuiltinFn::Abs
            | BuiltinFn::Sign
            | BuiltinFn::Floor
            | BuiltinFn::Ceil
            | BuiltinFn::Trunc
            | BuiltinFn::Round
            | BuiltinFn::RoundEven
            | BuiltinFn::Fract
            | BuiltinFn::Radians
            | BuiltinFn::Degrees
            | BuiltinFn::IsNan
            | BuiltinFn::IsInf
            | BuiltinFn::Bits => {
                let (a, n) = arg(0);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    let x = a[i];
                    r[i] = match f {
                        BuiltinFn::Sin => x.sin(),
                        BuiltinFn::Cos => x.cos(),
                        BuiltinFn::Tan => x.tan(),
                        BuiltinFn::Asin => x.asin(),
                        BuiltinFn::Acos => x.acos(),
                        BuiltinFn::Atan => x.atan(),
                        BuiltinFn::Sinh => x.sinh(),
                        BuiltinFn::Cosh => x.cosh(),
                        BuiltinFn::Tanh => x.tanh(),
                        BuiltinFn::Asinh => x.asinh(),
                        BuiltinFn::Acosh => x.acosh(),
                        BuiltinFn::Atanh => x.atanh(),
                        BuiltinFn::Exp => x.exp(),
                        BuiltinFn::Log => x.ln(),
                        BuiltinFn::Exp2 => x.exp2(),
                        BuiltinFn::Log2 => x.log2(),
                        BuiltinFn::Sqrt => x.sqrt(),
                        BuiltinFn::InverseSqrt => 1.0 / x.sqrt(),
                        BuiltinFn::Abs if scalar == Base::Int => slot(int(x).wrapping_abs()),
                        BuiltinFn::Sign if scalar == Base::Int => slot(int(x).signum()),
                        BuiltinFn::Bits => x,
                        BuiltinFn::Abs => x.abs(),
                        BuiltinFn::Sign => {
                            if x > 0.0 {
                                1.0
                            } else if x < 0.0 {
                                -1.0
                            } else {
                                0.0
                            }
                        }
                        BuiltinFn::Floor => x.floor(),
                        BuiltinFn::Ceil => x.ceil(),
                        BuiltinFn::Trunc => x.trunc(),
                        BuiltinFn::Round => x.round(),
                        BuiltinFn::RoundEven => x.round_ties_even(),
                        BuiltinFn::Fract => x - x.floor(),
                        BuiltinFn::Radians => x.to_radians(),
                        BuiltinFn::Degrees => x.to_degrees(),
                        BuiltinFn::IsNan => bool_f(x.is_nan()),
                        BuiltinFn::IsInf => bool_f(x.is_infinite()),
                        _ => 0.0,
                    };
                }
                push1(self, r, n);
            }
            BuiltinFn::DFdx | BuiltinFn::DFdy | BuiltinFn::Fwidth => {
                let (_, n) = arg(0);
                let mut r = [0.0f32; 4];
                if let Some([dx, dy]) = self.grad {
                    let [sx, sy] = self.grad_scale;
                    for i in 0..n {
                        r[i] = match f {
                            BuiltinFn::DFdx => dx[i] * sx,
                            BuiltinFn::DFdy => dy[i] * sy,
                            _ => (dx[i] * sx).abs() + (dy[i] * sy).abs(),
                        };
                    }
                }
                push1(self, r, n);
            }
            BuiltinFn::Atan2 => {
                let (y, n) = arg(0);
                let (x, _) = arg(1);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    r[i] = y[i].atan2(x[i]);
                }
                push1(self, r, n);
            }
            BuiltinFn::Pow | BuiltinFn::Mod => {
                let (a, n) = arg(0);
                let (b, m) = arg(1);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    let y = if m == 1 { b[0] } else { b[i] };
                    r[i] = if f == BuiltinFn::Pow {
                        a[i].powf(y)
                    } else {
                        a[i] - y * (a[i] / y).floor()
                    };
                }
                push1(self, r, n);
            }
            BuiltinFn::Min | BuiltinFn::Max => {
                let (a, n) = arg(0);
                let (b, m) = arg(1);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    let y = if m == 1 { b[0] } else { b[i] };
                    r[i] = limit(scalar, f == BuiltinFn::Max, a[i], y);
                }
                push1(self, r, n);
            }
            BuiltinFn::Clamp => {
                let (a, n) = arg(0);
                let (lo, ln) = arg(1);
                let (hi, hn) = arg(2);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    let l = if ln == 1 { lo[0] } else { lo[i] };
                    let h = if hn == 1 { hi[0] } else { hi[i] };
                    r[i] = limit(scalar, false, limit(scalar, true, a[i], l), h);
                }
                push1(self, r, n);
            }
            BuiltinFn::Mix => {
                let (a, n) = arg(0);
                let (b, bn) = arg(1);
                let (c, cn) = arg(2);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    let bb = if bn == 1 { b[0] } else { b[i] };
                    let cc = if cn == 1 { c[0] } else { c[i] };
                    r[i] = a[i] + (bb - a[i]) * cc;
                }
                push1(self, r, n);
            }
            BuiltinFn::MixBool => {
                let (a, n) = arg(0);
                let (b, _) = arg(1);
                let (c, _) = arg(2);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    r[i] = if c[i] != 0.0 { b[i] } else { a[i] };
                }
                push1(self, r, n);
            }
            BuiltinFn::Step => {
                let (edge, en) = arg(0);
                let (x, n) = arg(1);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    let e = if en == 1 { edge[0] } else { edge[i] };
                    r[i] = if x[i] < e { 0.0 } else { 1.0 };
                }
                push1(self, r, n);
            }
            BuiltinFn::SmoothStep => {
                let (e0, n0) = arg(0);
                let (e1, n1) = arg(1);
                let (x, n) = arg(2);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    let a = if n0 == 1 { e0[0] } else { e0[i] };
                    let b = if n1 == 1 { e1[0] } else { e1[i] };
                    let t = ((x[i] - a) / (b - a)).clamp(0.0, 1.0);
                    r[i] = t * t * (3.0 - 2.0 * t);
                }
                push1(self, r, n);
            }
            BuiltinFn::Length => {
                let (a, n) = arg(0);
                let sum: f32 = a[..n].iter().map(|v| v * v).sum();
                self.stack.push(sum.sqrt());
            }
            BuiltinFn::Distance => {
                let (a, n) = arg(0);
                let (b, _) = arg(1);
                let sum: f32 = (0..n).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum();
                self.stack.push(sum.sqrt());
            }
            BuiltinFn::Dot => {
                let (a, n) = arg(0);
                let (b, _) = arg(1);
                let mut sum = 0.0;
                for i in 0..n {
                    sum += a[i] * b[i];
                }
                self.stack.push(sum);
            }
            BuiltinFn::Cross => {
                let (a, _) = arg(0);
                let (b, _) = arg(1);
                self.stack.extend_from_slice(&[
                    a[1] * b[2] - a[2] * b[1],
                    a[2] * b[0] - a[0] * b[2],
                    a[0] * b[1] - a[1] * b[0],
                ]);
            }
            BuiltinFn::Normalize => {
                let (a, n) = arg(0);
                let len: f32 = a[..n].iter().map(|v| v * v).sum::<f32>().sqrt();
                let mut r = [0.0f32; 4];
                if len > 0.0 {
                    for i in 0..n {
                        r[i] = a[i] / len;
                    }
                }
                push1(self, r, n);
            }
            BuiltinFn::FaceForward => {
                let (a, n) = arg(0);
                let (b, _) = arg(1);
                let (c, _) = arg(2);
                let dot: f32 = (0..n).map(|i| b[i] * c[i]).sum();
                let sign = if dot < 0.0 { 1.0 } else { -1.0 };
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    r[i] = a[i] * sign;
                }
                push1(self, r, n);
            }
            BuiltinFn::Reflect => {
                let (i, n) = arg(0);
                let (normal, _) = arg(1);
                let dot: f32 = (0..n).map(|k| i[k] * normal[k]).sum();
                let mut r = [0.0f32; 4];
                for k in 0..n {
                    r[k] = i[k] - 2.0 * dot * normal[k];
                }
                push1(self, r, n);
            }
            BuiltinFn::Refract => {
                let (i, n) = arg(0);
                let (normal, _) = arg(1);
                let (eta, _) = arg(2);
                let eta = eta[0];
                let dot: f32 = (0..n).map(|k| normal[k] * i[k]).sum();
                let k = 1.0 - eta * eta * (1.0 - dot * dot);
                let mut r = [0.0f32; 4];
                if k >= 0.0 {
                    for j in 0..n {
                        r[j] = eta * i[j] - (eta * dot + k.sqrt()) * normal[j];
                    }
                }
                push1(self, r, n);
            }
            BuiltinFn::LessThan
            | BuiltinFn::LessThanEqual
            | BuiltinFn::GreaterThan
            | BuiltinFn::GreaterThanEqual
            | BuiltinFn::EqualVec
            | BuiltinFn::NotEqualVec => {
                let (a, n) = arg(0);
                let (b, _) = arg(1);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    let op = match f {
                        BuiltinFn::LessThan => BinOp::Less,
                        BuiltinFn::LessThanEqual => BinOp::LessEq,
                        BuiltinFn::GreaterThan => BinOp::Greater,
                        BuiltinFn::GreaterThanEqual => BinOp::GreaterEq,
                        BuiltinFn::EqualVec => BinOp::Equal,
                        _ => BinOp::NotEqual,
                    };
                    r[i] = scalar_bin(op, scalar, a[i], b[i]);
                }
                self.stack.extend_from_slice(&r[..n]);
            }
            BuiltinFn::Any | BuiltinFn::All => {
                let (a, n) = arg(0);
                let value = if f == BuiltinFn::Any {
                    a[..n].iter().any(|v| *v != 0.0)
                } else {
                    a[..n].iter().all(|v| *v != 0.0)
                };
                self.stack.push(bool_f(value));
            }
            BuiltinFn::Not => {
                let (a, n) = arg(0);
                let mut r = [0.0f32; 4];
                for i in 0..n {
                    r[i] = bool_f(a[i] == 0.0);
                }
                self.stack.extend_from_slice(&r[..n]);
            }
            BuiltinFn::PackSnorm2x16 | BuiltinFn::PackUnorm2x16 | BuiltinFn::PackHalf2x16 => {
                let (a, _) = arg(0);
                let half = |v: f32| match f {
                    BuiltinFn::PackSnorm2x16 => {
                        (v.clamp(-1.0, 1.0) * 32767.0).round() as i16 as u16
                    }
                    BuiltinFn::PackUnorm2x16 => (v.clamp(0.0, 1.0) * 65535.0).round() as u16,
                    _ => f32_to_f16(v),
                };
                let bits = u32::from(half(a[1])) << 16 | u32::from(half(a[0]));
                self.stack.push(f32::from_bits(bits));
            }
            BuiltinFn::UnpackSnorm2x16 | BuiltinFn::UnpackUnorm2x16 | BuiltinFn::UnpackHalf2x16 => {
                let (a, _) = arg(0);
                let bits = a[0].to_bits();
                for half in [bits as u16, (bits >> 16) as u16] {
                    self.stack.push(match f {
                        BuiltinFn::UnpackSnorm2x16 => (f32::from(half as i16) / 32767.0).max(-1.0),
                        BuiltinFn::UnpackUnorm2x16 => f32::from(half) / 65535.0,
                        _ => f16_to_f32(half),
                    });
                }
            }
            BuiltinFn::MatrixCompMult
            | BuiltinFn::Transpose
            | BuiltinFn::Determinant
            | BuiltinFn::Inverse
            | BuiltinFn::OuterProduct
            | BuiltinFn::Tex(_) => {}
        }
    }

    /// Texture built-ins: arguments are popped in declaration order
    /// (sampler, coordinate, lod/gradients, offset, bias).
    fn texture(&mut self, call: TexCall, ret: Ty, args: &[Ty]) {
        let total: usize = args.iter().map(|t| t.slots()).sum();
        let vals = self.pop_dyn(total);
        let unit = vals[0].to_bits() as usize;
        let kind = call.kind;
        let sampler = self
            .samplers
            .get(unit * 4 + kind.dim.index())
            .and_then(|s| s.as_ref());
        let mut at = 1usize;
        let mut take = |i: usize| -> [f32; 4] {
            let n = args.get(i).map(|t| t.slots()).unwrap_or(0);
            let mut v = [0.0f32; 4];
            let m = n.min(4);
            v[..m].copy_from_slice(&vals[at..at + m]);
            at += n;
            v
        };
        if call.op == TexOp::Size {
            let lod = int(take(1)[0]);
            let size = sampler.map(|s| s.size(lod)).unwrap_or([0, 0, 0]);
            let n = ret.slots();
            for v in size.iter().take(n) {
                self.stack.push(slot(*v));
            }
            return;
        }
        let coord_ty = args.get(1).copied().unwrap_or(Ty::new(Base::Vec2));
        let mut coord = take(1);
        let mut lod = 0.0f32;
        let mut grads: Option<([f32; 4], [f32; 4])> = None;
        let mut next = 2usize;
        match call.op {
            TexOp::Lod | TexOp::Fetch => {
                lod = take(next)[0];
                next += 1;
            }
            TexOp::Grad => {
                let dx = take(next);
                let dy = take(next + 1);
                grads = Some((dx, dy));
                next += 2;
            }
            _ => {}
        }
        let mut offset = [0i32; 3];
        if call.offset {
            let o = take(next);
            offset = [int(o[0]), int(o[1]), int(o[2])];
            next += 1;
        }
        let bias = if call.bias { take(next)[0] } else { 0.0 };
        let n = coord_ty.slots();
        if call.proj && n > 1 {
            let q = coord[n - 1];
            if q != 0.0 {
                // Divide everything but q (for 2D from vec4 only xy and the
                // shadow reference in z are used).
                for c in coord.iter_mut().take(n - 1) {
                    *c /= q;
                }
            }
        }
        let fallback = match kind.ret {
            _ if kind.shadow => [0.0; 4],
            SamplerRet::Float => [0.0, 0.0, 0.0, 1.0],
            _ => [0.0, 0.0, 0.0, slot(1)],
        };
        let Some(sampler) = sampler else {
            self.stack
                .extend_from_slice(&fallback[..ret.slots().min(4)]);
            return;
        };
        if call.op == TexOp::Fetch {
            let c = sampler.fetch(
                [
                    int(coord[0]) + offset[0],
                    int(coord[1]) + offset[1],
                    int(coord[2]) + offset[2],
                ],
                int(lod),
            );
            self.stack.extend_from_slice(&c[..ret.slots().min(4)]);
            return;
        }
        let dims = kind.coord_dims();
        let lod = match call.op {
            TexOp::Lod => lod,
            TexOp::Grad => {
                let (dx, dy) = grads.unwrap_or_default();
                sampler.lod_from_grad([dx[0], dx[1], dx[2]], [dy[0], dy[1], dy[2]], dims)
            }
            _ => match (self.compiled.stage, self.grad) {
                (Stage::Fragment, Some([dx, dy])) => {
                    sampler.lod_from_grad([dx[0], dx[1], dx[2]], [dy[0], dy[1], dy[2]], dims) + bias
                }
                _ => bias,
            },
        };
        if kind.shadow {
            let reference = match (kind.dim, call.proj) {
                (Dim::D2, _) => coord[2],
                _ => coord[3],
            };
            let v = sampler.sample_compare(coord, reference, lod);
            self.stack.push(v);
            return;
        }
        let c = sampler.sample(coord, lod, offset);
        self.stack.extend_from_slice(&c[..ret.slots().min(4)]);
    }
}

/// Operand of `instr` that a derivative applies to: (slots, distance of
/// its first slot from the stack top, components used) — `None` when the
/// instruction needs no derivative.
fn grad_operand(instr: &Instr, stage: Stage) -> Option<(usize, usize, Option<SamplerKind>)> {
    let Instr::CallBuiltin { f, args, .. } = instr else {
        return None;
    };
    match f {
        BuiltinFn::DFdx | BuiltinFn::DFdy | BuiltinFn::Fwidth => {
            let n = args.first()?.slots();
            Some((n.min(4), n, None))
        }
        BuiltinFn::Tex(call) if call.op == TexOp::Implicit && stage == Stage::Fragment => {
            let coord = args.get(1)?.slots();
            let after: usize = args.iter().skip(2).map(|t| t.slots()).sum();
            Some((coord.min(4), coord + after, Some(call.kind)))
        }
        _ => None,
    }
}

/// Run a 2×2 quad of fragment invocations in lockstep: lane 0 = (x, row),
/// 1 = (x + 1, row), 2 = (x, row + 1), 3 = (x + 1, row + 1). Lanes not
/// covered by the primitive still run (helper invocations) so derivatives
/// exist; their results are ignored by the caller.
pub fn run_quad(lanes: &mut [Vm<'_>; 4]) {
    for lane in lanes.iter_mut() {
        lane.start();
    }
    loop {
        // The most-behind instruction: deepest call, then lowest pc (keeps
        // lanes together through structured if/else and loops).
        let mut best: Option<(usize, u32, u32)> = None;
        for lane in lanes.iter() {
            if let Some(k) = lane.key() {
                best = Some(match best {
                    None => k,
                    Some(b) => {
                        if k.0 > b.0 || (k.0 == b.0 && (k.1, k.2) < (b.1, b.2)) {
                            k
                        } else {
                            b
                        }
                    }
                });
            }
        }
        let Some(key) = best else {
            break;
        };
        let mut part = [false; 4];
        for (i, lane) in lanes.iter().enumerate() {
            part[i] = lane.key() == Some(key);
        }
        let lead = part.iter().position(|p| *p).unwrap_or(0);
        if let Some(instr) = lanes[lead].current()
            && let Some((n, back, kind)) = grad_operand(instr, lanes[lead].compiled.stage)
        {
            let mut values = [[0.0f32; 4]; 4];
            for (i, lane) in lanes.iter().enumerate() {
                if !part[i] {
                    continue;
                }
                let len = lane.stack.len();
                if len < back {
                    continue;
                }
                let at = len - back;
                let mut v = [0.0f32; 4];
                v[..n].copy_from_slice(&lane.stack[at..at + n]);
                if let Some(kind) = kind
                    && kind.dim == Dim::Cube
                {
                    let (_, s, t) = cube_face(v[0], v[1], v[2]);
                    v = [s, t, 0.0, 0.0];
                }
                values[i] = v;
            }
            for i in 0..4 {
                if !part[i] {
                    continue;
                }
                let row = [i & !1, i | 1];
                let other_row = [row[0] ^ 2, row[1] ^ 2];
                let col = [i & !2, i | 2];
                let other_col = [col[0] ^ 1, col[1] ^ 1];
                let diff = |pair: [usize; 2]| -> Option<[f32; 4]> {
                    if part[pair[0]] && part[pair[1]] {
                        let mut d = [0.0f32; 4];
                        for k in 0..4 {
                            d[k] = values[pair[1]][k] - values[pair[0]][k];
                        }
                        Some(d)
                    } else {
                        None
                    }
                };
                let dx = diff(row).or_else(|| diff(other_row)).unwrap_or([0.0; 4]);
                // Window y grows upwards: the lower lane is y - 1.
                let dy = diff(col)
                    .or_else(|| diff(other_col))
                    .map(|d| d.map(|v| -v))
                    .unwrap_or([0.0; 4]);
                lanes[i].grad = Some([dx, dy]);
            }
        }
        for (i, lane) in lanes.iter_mut().enumerate() {
            if part[i] {
                lane.step();
            }
        }
    }
}

/// Convert one component of scalar type `from` to `to`.
fn convert_scalar(v: f32, from: Base, to: Base) -> f32 {
    let integer = |ty: Base| matches!(ty, Base::Int | Base::UInt);
    match (from, to) {
        (Base::Bool, _) if integer(to) => slot(i32::from(v != 0.0)),
        (_, Base::Bool) if integer(from) => bool_f(int(v) != 0),
        (_, Base::Bool) => bool_f(v != 0.0),
        (Base::Int, Base::Float) => int(v) as f32,
        (Base::UInt, Base::Float) => v.to_bits() as f32,
        (Base::Float, Base::Int) => slot(v as i32),
        (Base::Float, Base::UInt) => f32::from_bits(v as u32),
        _ => v,
    }
}

/// `max` or `min` of two components of type `ty`.
fn limit(ty: Base, max: bool, a: f32, b: f32) -> f32 {
    match (ty, max) {
        (Base::Int, true) => slot(int(a).max(int(b))),
        (Base::Int, false) => slot(int(a).min(int(b))),
        (Base::UInt, true) => f32::from_bits(a.to_bits().max(b.to_bits())),
        (Base::UInt, false) => f32::from_bits(a.to_bits().min(b.to_bits())),
        (_, true) => a.max(b),
        (_, false) => a.min(b),
    }
}

fn determinant(m: &[f32; 16], n: usize) -> f32 {
    match n {
        2 => m[0] * m[3] - m[2] * m[1],
        3 => {
            m[0] * (m[4] * m[8] - m[7] * m[5]) - m[3] * (m[1] * m[8] - m[7] * m[2])
                + m[6] * (m[1] * m[5] - m[4] * m[2])
        }
        4 => {
            let inv = inverse_adj4(m);
            m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12]
        }
        _ => 0.0,
    }
}

/// Adjugate of a 4×4 column-major matrix (the inverse times the
/// determinant).
fn inverse_adj4(m: &[f32; 16]) -> [f32; 16] {
    let mut inv = [0.0f32; 16];
    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
        + m[9] * m[7] * m[14]
        + m[13] * m[6] * m[11]
        - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
        - m[8] * m[7] * m[14]
        - m[12] * m[6] * m[11]
        + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
        + m[8] * m[7] * m[13]
        + m[12] * m[5] * m[11]
        - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
        - m[8] * m[6] * m[13]
        - m[12] * m[5] * m[10]
        + m[12] * m[6] * m[9];
    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
        - m[9] * m[3] * m[14]
        - m[13] * m[2] * m[11]
        + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
        + m[8] * m[3] * m[14]
        + m[12] * m[2] * m[11]
        - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
        - m[8] * m[3] * m[13]
        - m[12] * m[1] * m[11]
        + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
        + m[8] * m[2] * m[13]
        + m[12] * m[1] * m[10]
        - m[12] * m[2] * m[9];
    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
        + m[5] * m[3] * m[14]
        + m[13] * m[2] * m[7]
        - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
        - m[4] * m[3] * m[14]
        - m[12] * m[2] * m[7]
        + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
        + m[4] * m[3] * m[13]
        + m[12] * m[1] * m[7]
        - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
        - m[4] * m[2] * m[13]
        - m[12] * m[1] * m[6]
        + m[12] * m[2] * m[5];
    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
        - m[5] * m[3] * m[10]
        - m[9] * m[2] * m[7]
        + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
        + m[4] * m[3] * m[10]
        + m[8] * m[2] * m[7]
        - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
        - m[4] * m[3] * m[9]
        - m[8] * m[1] * m[7]
        + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
        + m[4] * m[2] * m[9]
        + m[8] * m[1] * m[6]
        - m[8] * m[2] * m[5];
    inv
}

fn inverse(m: &[f32; 16], n: usize) -> [f32; 16] {
    let mut r = [0.0f32; 16];
    match n {
        2 => {
            let det = determinant(m, 2);
            r[0] = m[3] / det;
            r[1] = -m[1] / det;
            r[2] = -m[2] / det;
            r[3] = m[0] / det;
        }
        3 => {
            let det = determinant(m, 3);
            let a = |c: usize, row: usize| m[c * 3 + row];
            // Column-major: r[c*3+row] = cofactor(row, c)^T / det.
            r[0] = (a(1, 1) * a(2, 2) - a(2, 1) * a(1, 2)) / det;
            r[1] = (a(2, 1) * a(0, 2) - a(0, 1) * a(2, 2)) / det;
            r[2] = (a(0, 1) * a(1, 2) - a(1, 1) * a(0, 2)) / det;
            r[3] = (a(2, 0) * a(1, 2) - a(1, 0) * a(2, 2)) / det;
            r[4] = (a(0, 0) * a(2, 2) - a(2, 0) * a(0, 2)) / det;
            r[5] = (a(1, 0) * a(0, 2) - a(0, 0) * a(1, 2)) / det;
            r[6] = (a(1, 0) * a(2, 1) - a(2, 0) * a(1, 1)) / det;
            r[7] = (a(2, 0) * a(0, 1) - a(0, 0) * a(2, 1)) / det;
            r[8] = (a(0, 0) * a(1, 1) - a(1, 0) * a(0, 1)) / det;
        }
        4 => {
            let inv = inverse_adj4(m);
            let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
            for i in 0..16 {
                r[i] = inv[i] / det;
            }
        }
        _ => {}
    }
    r
}

fn pick(v: &[f32; 16], n: usize, i: usize) -> f32 {
    if n == 0 {
        0.0
    } else if n == 1 {
        v[0]
    } else {
        v[i.min(n - 1)]
    }
}

fn scalar_bin(op: BinOp, ty: Base, a: f32, b: f32) -> f32 {
    if matches!(ty, Base::Int | Base::UInt) {
        // Exact in 64 bits, then cut to 32.
        let wide = |v: f32| match ty {
            Base::Int => i64::from(int(v)),
            _ => i64::from(v.to_bits()),
        };
        let (x, y) = (wide(a), wide(b));
        let v = match op {
            BinOp::Add => x + y,
            BinOp::Sub => x - y,
            BinOp::Mul => x.wrapping_mul(y),
            BinOp::Div => x.checked_div(y).unwrap_or(0),
            BinOp::Mod => x.checked_rem(y).unwrap_or(0),
            BinOp::BitAnd => x & y,
            BinOp::BitOr => x | y,
            BinOp::BitXor => x ^ y,
            BinOp::Shl => x << (y & 31),
            BinOp::Shr => x >> (y & 31),
            BinOp::Less => return bool_f(x < y),
            BinOp::LessEq => return bool_f(x <= y),
            BinOp::Greater => return bool_f(x > y),
            BinOp::GreaterEq => return bool_f(x >= y),
            BinOp::Equal => return bool_f(x == y),
            BinOp::NotEqual => return bool_f(x != y),
            BinOp::And | BinOp::Or | BinOp::Xor => 0,
        };
        return slot(v as i32);
    }
    match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div => a / b,
        BinOp::Mod => a - b * (a / b).floor(),
        BinOp::Less => bool_f(a < b),
        BinOp::LessEq => bool_f(a <= b),
        BinOp::Greater => bool_f(a > b),
        BinOp::GreaterEq => bool_f(a >= b),
        BinOp::Equal => bool_f(a == b),
        BinOp::NotEqual => bool_f(a != b),
        BinOp::And => bool_f(a != 0.0 && b != 0.0),
        BinOp::Or => bool_f(a != 0.0 || b != 0.0),
        BinOp::Xor => bool_f((a != 0.0) != (b != 0.0)),
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => 0.0,
    }
}

fn bool_f(v: bool) -> f32 {
    if v { 1.0 } else { 0.0 }
}
